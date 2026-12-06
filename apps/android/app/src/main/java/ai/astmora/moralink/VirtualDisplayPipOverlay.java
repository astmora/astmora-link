package ai.astmora.moralink;

import android.content.Context;
import android.content.res.ColorStateList;
import android.graphics.Canvas;
import android.graphics.Matrix;
import android.graphics.Outline;
import android.graphics.Paint;
import android.graphics.PixelFormat;
import android.graphics.RectF;
import android.graphics.SurfaceTexture;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.media.MediaCodec;
import android.media.MediaFormat;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.provider.Settings;
import android.text.TextUtils;
import android.util.DisplayMetrics;
import android.util.Log;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.HapticFeedbackConstants;
import android.view.MotionEvent;
import android.view.Surface;
import android.view.TextureView;
import android.view.View;
import android.view.ViewOutlineProvider;
import android.view.WindowManager;
import android.view.animation.DecelerateInterpolator;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.TextView;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;
import org.json.JSONObject;

/**
 * 手机端无边界全自由悬浮小窗（5 处自由调宽高 + GPU 无拉伸矩阵渲染 + 零干扰 Agent 定位）：
 * - 底层 VirtualDisplay 分辨率全程锁死不变（如 1088×2400），无论小窗如何自由拉宽、拉矮、拉方、移动或贴边，
 *   Agent 的截图、OCR、无障碍节点坐标与点击注入 100% 不受任何影响；
 * - 零上下冗余栏，100% 圆角视频画面，5 处独立自由调节区：
 *   * 左下角 ╰ / 右下角 ╯：自由独立调节任意宽 + 高（不锁比例；双击底角一键恢复虚拟屏原生 9:20 比例）；
 *   * 左边缘 / 右边缘：单独拉宽或拉窄；
 *   * 底边缘中段：单独拉高或拉矮；
 * - GPU TextureView.setTransform 无拉伸渲染，支持两种无畸变显示模式（侧边竖条 `满/全` 一键切换）：
 *   * 铺满模式（CENTER_CROP，默认）：任意比例铺满无黑边、不拉伸，且 AI 操作落点在视野外时自动平滑追焦；
 *   * 完整模式（FIT_CENTER）：完整显示整块虚拟屏不裁切、不拉伸；
 * - 用户直控触控坐标与 Agent 手势可视化动画全部经过同一套视口矩阵精确对齐；
 * - 顶部居中极简抓手胶囊：拖动移动 / 拖出左右边缘自动吸附为侧边条（内滑呼出）/ 单击在左右侧弹出竖条控制 / 双击一键切主屏。
 */
final class VirtualDisplayPipOverlay {
    private static final String TAG = "MoraPipOverlay";
    private static final int MAX_AU_BYTES = 4 * 1024 * 1024;
    private static final long MAIN_CONFLICT_GRACE_MS = 2_500L;
    private static final long AGENT_BUSY_GUARD_MS = 2_200L;
    private static final long SIDE_RAIL_AUTO_HIDE_MS = 5_500L;
    private static final long DOUBLE_TAP_WINDOW_MS = 320L;
    private static final int CARD_CORNER_DP = 22;
    private static final int CHROME_HEIGHT_DP = 0;
    private static final int IDLE_RIM_COLOR = 0x3DFFFFFF;
    private static final int ACTIVE_RIM_COLOR = 0xE638BDF8;

    static final String SIZE_SMALL = "small";
    static final String SIZE_MEDIUM = "medium";
    static final String SIZE_LARGE = "large";
    static final String SIZE_CUSTOM = "custom";

    private static final int RESIZE_NONE = 0;
    private static final int RESIZE_LEFT = 1;
    private static final int RESIZE_RIGHT = 2;
    private static final int RESIZE_BOTTOM = 4;

    interface ActionBridge {
        void onBringToMain(String pkg, int displayId);
        void onCloseVirtual(String pkg, int displayId);
        void onSendBackKey(int displayId);
        boolean isVirtualSessionAlive(int displayId);
        boolean onCloseIfMainForeground(String pkg);
        int[] onResizeVirtual(int displayId, int width, int height);
        boolean onSetVirtualMuted(String pkg, int displayId, boolean muted);
    }

    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    private static final Object STATE_LOCK = new Object();
    private static final AtomicInteger EPOCH = new AtomicInteger(0);

    private static volatile boolean visible = false;
    private static volatile boolean docked = false;
    private static volatile boolean dockLeft = false;
    private static volatile boolean interactive = true;
    private static volatile boolean audioMuted = true;
    private static volatile boolean fillCropMode = true; // true=铺满(CENTER_CROP), false=完整(FIT_CENTER)
    private static volatile boolean streamConnected = false;
    private static volatile int activeDisplayId = -1;
    private static volatile int activePort = -1;
    private static volatile String activePkg = "";
    private static volatile String activeLabel = "";
    private static volatile int vdWidth = 1088;
    private static volatile int vdHeight = 2400;
    private static volatile int origVdWidth = 1088;
    private static volatile int origVdHeight = 2400;
    private static volatile long lastAgentTouchMs = 0L;
    private static volatile int pendingReflowDisplayId = -1;
    private static volatile int pendingReflowW = 0;
    private static volatile int pendingReflowH = 0;
    private static volatile boolean reflowInFlight = false;
    private static volatile String currentSize = SIZE_MEDIUM;
    private static volatile int customVideoW = 0;
    private static volatile int customVideoH = 0;
    private static volatile String statusCaption = "";
    private static volatile long estimatedFps = 0;
    private static volatile long shownAtMs = 0L;

    private static volatile ActionBridge actionBridge;
    private static volatile long viewerHandle = 0;
    private static volatile boolean decodingActive = false;
    private static Thread streamThread;
    private static ExecutorService ioExecutor;

    private static final Object RENDER_LOCK = new Object();
    private static Surface activeSurface;
    private static MediaCodec decoder;
    private static int codecConfigGen = -1;
    private static int codecW = 0;
    private static int codecH = 0;
    private static long lastIdrRequestMs = 0L;

    private static final class MenuButton {
        final LinearLayout view;
        final GradientDrawable bg;
        final PipIconView icon;
        final TextView label;

        MenuButton(LinearLayout view, GradientDrawable bg, PipIconView icon, TextView label) {
            this.view = view;
            this.bg = bg;
            this.icon = icon;
            this.label = label;
        }
    }

    // UI references (main thread only)
    private static WindowManager windowManager;
    private static WindowManager.LayoutParams windowParams;
    private static FrameLayout rootContainer;
    private static FrameLayout videoCard;
    private static FrameLayout videoSurfaceBox;
    private static LinearLayout centerMenuCard;
    private static LinearLayout edgeSidebar;
    private static GradientDrawable cardBorderDrawable;
    private static GradientDrawable sidebarBgDrawable;
    private static PipIconView topMenuDotsIcon;
    private static View bottomPullPill;
    private static GradientDrawable bottomPullPillBg;
    private static View sidebarDot;
    private static PipIconView sidebarChevronIcon;
    private static PipIconView sidebarMuteIcon;
    private static TextureView textureView;
    private static LinearLayout placeholderContainer;
    private static TextView placeholderTitle;
    private static TextView placeholderView;
    private static TextView toastPillView;
    private static AgentGestureOverlay.GestureCanvasView gestureCanvas;
    private static CornerResizeHandleView leftResizeHandle;
    private static CornerResizeHandleView rightResizeHandle;
    private static View leftEdgeHandle;
    private static View rightEdgeHandle;
    private static FrameLayout bottomPullZone;
    private static MenuButton menuModeBtn;
    private static MenuButton menuMuteBtn;
    private static MenuButton menuFillBtn;
    private static MenuButton menuDockBtn;

    // Viewport matrix state (main thread only)
    private static float vpOriginX = 0f;
    private static float vpOriginY = 0f;
    private static float vpDrawW = 0f;
    private static float vpDrawH = 0f;
    private static float focusNormX = 0.5f;
    private static float focusNormY = 0.5f;

    private static boolean sideRailVisible = false;
    private static long sideRailHideAtMs = 0L;
    private static long lastGrabberTapMs = 0L;
    private static long lastCornerTapMs = 0L;

    private static int savedExpandedX = Integer.MIN_VALUE;
    private static int savedExpandedY = Integer.MIN_VALUE;
    private static int savedSidebarY = Integer.MIN_VALUE;
    private static long prevStatsTimeMs = 0L;
    private static long prevStatsFrames = 0L;
    private static long lastActionHighlightUntilMs = 0L;
    private static long lastToastHideAtMs = 0L;
    private static long lastDockedAliveCheckMs = 0L;
    private static boolean edgeSnapReady = false;
    private static boolean activelyResizing = false;
    private static boolean pullExpandReady = false;

    private VirtualDisplayPipOverlay() {}

    static void setActionBridge(ActionBridge bridge) {
        actionBridge = bridge;
    }

    static boolean isTrackingPackage(String pkg) {
        return visible && pkg != null && !pkg.isEmpty() && pkg.equals(activePkg);
    }

    static boolean isShowingDisplay(int displayId) {
        return visible && displayId > 0 && displayId == activeDisplayId;
    }

    static void onVirtualMutedChanged(int displayId, boolean muted) {
        if (displayId <= 0 || displayId == activeDisplayId) {
            audioMuted = muted;
            MAIN.post(() -> {
                if (visible) {
                    updateRailButtons();
                    showToastPillOnMain(muted ? "虚拟屏已静音" : "虚拟屏已恢复声音", 1600L);
                }
            });
        }
    }

    static int[] getVirtualDisplayDimensions(int displayId) {
        if (displayId > 0 && displayId == activeDisplayId && vdWidth > 0 && vdHeight > 0) {
            return new int[] { vdWidth, vdHeight };
        }
        return null;
    }

    static void markAgentActivity(int displayId) {
        if (displayId > 0 && displayId == activeDisplayId) {
            lastAgentTouchMs = System.currentTimeMillis();
        }
    }

    static void onVirtualResized(int displayId, int newW, int newH) {
        onVirtualResized(displayId, newW, newH, null);
    }

    static void onVirtualResized(int displayId, int newW, int newH, String toastOverride) {
        if (displayId <= 0 || displayId != activeDisplayId || newW <= 0 || newH <= 0) {
            return;
        }
        vdWidth = newW;
        vdHeight = newH;
        MoraAccessibilityService.invalidateCachedSnapshot(displayId);
        final String msg = (toastOverride != null && !toastOverride.isEmpty())
                ? toastOverride
                : ("已重排 " + newW + "×" + newH);
        MAIN.post(() -> {
            if (visible && !docked && rootContainer != null && !activelyResizing) {
                focusNormX = 0.5f;
                focusNormY = 0.5f;
                applyTextureViewportTransform();
                showToastPillOnMain(msg, 1700L);
            }
        });
    }

    static void onMainDisplayPackageForeground(String pkg) {
        if (pkg == null || pkg.isEmpty()) {
            return;
        }
        if (visible && pkg.equals(activePkg) && (System.currentTimeMillis() - shownAtMs) < MAIN_CONFLICT_GRACE_MS) {
            return;
        }
        final ActionBridge bridge = actionBridge;
        if (bridge == null) {
            return;
        }
        ensureIoExecutor().execute(() -> {
            try {
                boolean closed = bridge.onCloseIfMainForeground(pkg);
                if (closed && visible && pkg.equals(activePkg)) {
                    hideAll();
                }
            } catch (Throwable ignored) {
            }
        });
    }

    static void onAgentGesture(int displayId, AgentGestureOverlay.GestureEvent ev, String caption) {
        if (!visible || displayId <= 0 || displayId != activeDisplayId) {
            return;
        }
        final String cleanCaption = (caption != null && !caption.trim().isEmpty())
                ? caption.trim()
                : "";
        if (!cleanCaption.isEmpty()) {
            statusCaption = cleanCaption;
        }
        lastActionHighlightUntilMs = System.currentTimeMillis() + 1800L;
        MAIN.post(() -> {
            if (!visible || displayId != activeDisplayId) {
                return;
            }
            if (rootContainer != null) {
                Context ctx = rootContainer.getContext();
                if (cardBorderDrawable != null && !activelyResizing && !edgeSnapReady && !pullExpandReady) {
                    cardBorderDrawable.setStroke(dp(ctx, 1.5f), 0xCC38BDF8);
                }
                if (sidebarBgDrawable != null) {
                    sidebarBgDrawable.setStroke(dp(ctx, 1.5f), 0xE638BDF8);
                }
            }
            if (topMenuDotsIcon != null) {
                topMenuDotsIcon.setTintColor(0xFF38BDF8);
            }
            setDotColor(sidebarDot, 0xFF38BDF8);
            if (!docked) {
                // 在铺满裁切模式下，自动平滑追焦到 AI 正在点击/输入的区域，确保操作全程在视野内
                if (fillCropMode && ev != null && ev.kind != AgentGestureOverlay.KIND_KEY) {
                    focusNormX = ev.kind == AgentGestureOverlay.KIND_SWIPE
                            ? ((ev.nx1 + ev.nx2) * 0.5f) : ev.nx1;
                    focusNormY = ev.kind == AgentGestureOverlay.KIND_SWIPE
                            ? ((ev.ny1 + ev.ny2) * 0.5f) : ev.ny1;
                    applyTextureViewportTransform();
                }
                if (gestureCanvas != null && ev != null) {
                    gestureCanvas.push(ev);
                }
                boolean hasInlineLabel = ev != null && !ev.label.isEmpty();
                if (!hasInlineLabel && !cleanCaption.isEmpty() && !activelyResizing) {
                    showToastPillOnMain(cleanCaption, 2200L);
                }
            }
        });
    }

    static JSONObject showSync(
            Context appCtx,
            int displayId,
            int port,
            String pkg,
            String label,
            int width,
            int height,
            String size,
            int customWidthDp,
            int customHeightDp,
            Boolean interactiveOpt,
            String caption,
            Boolean mutedOpt) {
        final CountDownLatch latch = new CountDownLatch(1);
        final AtomicReference<JSONObject> resultRef = new AtomicReference<>();
        MAIN.post(() -> {
            try {
                resultRef.set(showOnMain(
                        appCtx, displayId, port, pkg, label, width, height, size,
                        customWidthDp, customHeightDp, interactiveOpt, caption, mutedOpt));
            } catch (Throwable t) {
                Log.w(TAG, "showOnMain failed: " + t.getMessage(), t);
                resultRef.set(errorJson("启动虚拟屏小窗失败: " + t.getMessage()));
            } finally {
                latch.countDown();
            }
        });
        try {
            if (!latch.await(4000L, TimeUnit.MILLISECONDS)) {
                return errorJson("启动虚拟屏小窗超时");
            }
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            return errorJson("启动虚拟屏小窗被中断");
        }
        JSONObject out = resultRef.get();
        return out != null ? out : errorJson("启动虚拟屏小窗失败");
    }

    static JSONObject dockSync(String sideOpt) {
        final CountDownLatch latch = new CountDownLatch(1);
        final AtomicReference<JSONObject> ref = new AtomicReference<>();
        MAIN.post(() -> {
            try {
                if (!visible || rootContainer == null) {
                    ref.set(errorJson("当前没有打开的悬浮小窗"));
                } else {
                    Context ctx = rootContainer.getContext();
                    boolean left = decideDockLeft(ctx, sideOpt);
                    dockToEdgeOnMain(ctx, left);
                    ref.set(statusJson());
                }
            } finally {
                latch.countDown();
            }
        });
        try {
            latch.await(2000L, TimeUnit.MILLISECONDS);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
        JSONObject out = ref.get();
        return out != null ? out : statusJson();
    }

    static JSONObject undockSync() {
        final CountDownLatch latch = new CountDownLatch(1);
        final AtomicReference<JSONObject> ref = new AtomicReference<>();
        MAIN.post(() -> {
            try {
                if (!visible || rootContainer == null) {
                    ref.set(errorJson("当前没有打开的悬浮小窗"));
                } else {
                    if (docked) {
                        undockFromEdgeOnMain(rootContainer.getContext());
                    }
                    ref.set(statusJson());
                }
            } finally {
                latch.countDown();
            }
        });
        try {
            latch.await(2000L, TimeUnit.MILLISECONDS);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
        JSONObject out = ref.get();
        return out != null ? out : statusJson();
    }

    static JSONObject hideSync() {
        final CountDownLatch latch = new CountDownLatch(1);
        MAIN.post(() -> {
            try {
                hideOnMain();
            } finally {
                latch.countDown();
            }
        });
        try {
            latch.await(2000L, TimeUnit.MILLISECONDS);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
        return statusJson();
    }

    static void hideAll() {
        if (Looper.myLooper() == Looper.getMainLooper()) {
            hideOnMain();
        } else {
            MAIN.post(VirtualDisplayPipOverlay::hideOnMain);
        }
    }

    static void hideIfDisplayMatches(int displayId) {
        if (visible && (displayId <= 0 || displayId == activeDisplayId)) {
            hideAll();
        }
    }

    static JSONObject updateCaptionSync(String caption) {
        if (caption != null) {
            final String clean = caption.trim();
            statusCaption = clean;
            MAIN.post(() -> {
                if (visible && !clean.isEmpty()) {
                    showToastPillOnMain(clean, 3200L);
                }
            });
        }
        return statusJson();
    }

    static JSONObject setSideRailSync(boolean show) {
        final CountDownLatch latch = new CountDownLatch(1);
        MAIN.post(() -> {
            try {
                if (visible && !docked && rootContainer != null) {
                    if (show) {
                        showSideRailLocked(rootContainer.getContext());
                    } else {
                        hideSideRailLocked(rootContainer.getContext(), true);
                    }
                }
            } finally {
                latch.countDown();
            }
        });
        try {
            latch.await(1500L, TimeUnit.MILLISECONDS);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
        return statusJson();
    }

    static JSONObject statusJson() {
        JSONObject out = new JSONObject();
        try {
            out.put("ok", true);
            out.put("visible", visible);
            out.put("docked", docked);
            out.put("collapsed", docked);
            out.put("dockSide", dockLeft ? "left" : "right");
            out.put("sideRailVisible", sideRailVisible);
            out.put("menuVisible", sideRailVisible);
            out.put("fillMode", fillCropMode ? "crop" : "fit");
            out.put("pendingReflow", pendingReflowW > 0 && pendingReflowH > 0);
            out.put("displayId", activeDisplayId);
            out.put("port", activePort);
            out.put("pkg", activePkg);
            out.put("label", activeLabel);
            out.put("width", vdWidth);
            out.put("height", vdHeight);
            out.put("size", currentSize);
            if (videoCard != null && videoCard.getWidth() > 0 && videoCard.getHeight() > 0) {
                out.put("pipWidthPx", videoCard.getWidth());
                out.put("pipHeightPx", videoCard.getHeight());
            } else if (customVideoW > 0 && customVideoH > 0) {
                out.put("pipWidthPx", customVideoW);
                out.put("pipHeightPx", customVideoH);
            }
            out.put("interactive", interactive);
            out.put("muted", audioMuted);
            out.put("connected", streamConnected);
            out.put("fps", estimatedFps);
            out.put("caption", statusCaption);
        } catch (Throwable ignored) {
        }
        return out;
    }

    private static JSONObject showOnMain(
            Context appCtx,
            int displayId,
            int port,
            String pkg,
            String label,
            int width,
            int height,
            String size,
            int customWidthDp,
            int customHeightDp,
            Boolean interactiveOpt,
            String caption,
            Boolean mutedOpt) {
        if (displayId <= 0 || port <= 0) {
            return errorJson("无效的虚拟屏参数: displayId=" + displayId + ", port=" + port);
        }
        Context hostCtx = resolveOverlayContext(appCtx);
        if (hostCtx == null) {
            return errorJson("无障碍服务未连接且未授予悬浮窗权限，无法显示小窗");
        }
        int windowType = resolveWindowType(hostCtx);

        boolean sameDisplay = visible && activeDisplayId == displayId && activePort == port;
        boolean sameStream = sameDisplay && !docked;
        activeDisplayId = displayId;
        activePort = port;
        activePkg = pkg != null ? pkg : "";
        activeLabel = (label != null && !label.trim().isEmpty()) ? label.trim() : activePkg;
        if (width > 0 && height > 0) {
            vdWidth = width;
            vdHeight = height;
            if (!sameDisplay) {
                origVdWidth = width;
                origVdHeight = height;
            }
        }
        if (!sameDisplay) {
            pendingReflowDisplayId = -1;
            pendingReflowW = 0;
            pendingReflowH = 0;
        }
        if (customWidthDp > 0 && customHeightDp > 0) {
            currentSize = SIZE_CUSTOM;
            customVideoW = dp(hostCtx, customWidthDp);
            customVideoH = dp(hostCtx, customHeightDp);
        } else if (customWidthDp > 0) {
            float aspect = (vdWidth > 0 && vdHeight > 0) ? ((float) vdHeight / (float) vdWidth) : (2400f / 1088f);
            currentSize = SIZE_CUSTOM;
            customVideoW = dp(hostCtx, customWidthDp);
            customVideoH = Math.round(customVideoW * aspect);
        } else if (size != null && !size.trim().isEmpty()) {
            currentSize = normalizeSize(size);
            if (!SIZE_CUSTOM.equals(currentSize)) {
                customVideoW = 0;
                customVideoH = 0;
            }
        }
        if (interactiveOpt != null) {
            interactive = interactiveOpt;
        }
        if (mutedOpt != null) {
            audioMuted = mutedOpt;
        } else if (!sameDisplay) {
            audioMuted = true;
        }
        if (caption != null && !caption.trim().isEmpty()) {
            statusCaption = caption.trim();
        } else if (!sameStream) {
            statusCaption = "";
        }
        shownAtMs = System.currentTimeMillis();
        focusNormX = 0.5f;
        focusNormY = 0.5f;
        docked = false;

        if (rootContainer == null || windowManager == null) {
            attachOverlayWindow(hostCtx, windowType);
        } else {
            hideSideRailLocked(hostCtx, false);
            applyModeVisibility();
            if (placeholderTitle != null) {
                placeholderTitle.setText(activeLabel);
            }
            updateRailButtons();
            applyCurrentWindowGeometry(hostCtx);
        }

        if (!statusCaption.isEmpty()) {
            showToastPillOnMain(statusCaption, 3000L);
        }

        visible = true;
        if (!sameStream || viewerHandle == 0) {
            startStreamConnection(port);
        } else {
            long h = viewerHandle;
            if (h != 0) {
                NativeBridge.viewerRequestIdr(h);
            }
        }
        MAIN.removeCallbacks(HUD_TICK);
        MAIN.postDelayed(HUD_TICK, 500L);
        return statusJson();
    }

    private static void hideOnMain() {
        visible = false;
        docked = false;
        sideRailVisible = false;
        streamConnected = false;
        estimatedFps = 0;
        edgeSnapReady = false;
        activelyResizing = false;
        pullExpandReady = false;
        MAIN.removeCallbacks(HUD_TICK);
        stopStreamConnectionAsync();
        if (rootContainer != null && windowManager != null) {
            try {
                windowManager.removeViewImmediate(rootContainer);
            } catch (Throwable ignored) {
                try {
                    windowManager.removeView(rootContainer);
                } catch (Throwable ignored2) {
                }
            }
        }
        rootContainer = null;
        videoCard = null;
        videoSurfaceBox = null;
        centerMenuCard = null;
        edgeSidebar = null;
        cardBorderDrawable = null;
        sidebarBgDrawable = null;
        topMenuDotsIcon = null;
        bottomPullPill = null;
        bottomPullPillBg = null;
        sidebarDot = null;
        sidebarChevronIcon = null;
        sidebarMuteIcon = null;
        textureView = null;
        placeholderContainer = null;
        placeholderTitle = null;
        placeholderView = null;
        toastPillView = null;
        gestureCanvas = null;
        leftResizeHandle = null;
        rightResizeHandle = null;
        leftEdgeHandle = null;
        rightEdgeHandle = null;
        bottomPullZone = null;
        menuModeBtn = null;
        menuMuteBtn = null;
        menuFillBtn = null;
        menuDockBtn = null;
        windowManager = null;
        windowParams = null;
        synchronized (RENDER_LOCK) {
            releaseDecoderLocked();
            if (activeSurface != null) {
                try {
                    activeSurface.release();
                } catch (Throwable ignored) {
                }
                activeSurface = null;
            }
        }
    }

    private static Context resolveOverlayContext(Context appCtx) {
        MoraAccessibilityService svc = MoraAccessibilityService.current();
        if (svc != null) {
            return svc;
        }
        if (appCtx != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.M && Settings.canDrawOverlays(appCtx)) {
            return appCtx.getApplicationContext();
        }
        return null;
    }

    private static int resolveWindowType(Context hostCtx) {
        if (hostCtx instanceof MoraAccessibilityService) {
            return WindowManager.LayoutParams.TYPE_ACCESSIBILITY_OVERLAY;
        }
        return Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
                ? WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY
                : WindowManager.LayoutParams.TYPE_PHONE;
    }

    private static void attachOverlayWindow(Context ctx, int windowType) {
        windowManager = (WindowManager) ctx.getSystemService(Context.WINDOW_SERVICE);
        if (windowManager == null) {
            throw new IllegalStateException("WindowManager 不可用");
        }

        DisplayMetrics dm = ctx.getResources().getDisplayMetrics();
        int[] dims = computeVideoDimsPx(ctx, dm);
        int videoW = dims[0];
        int videoH = dims[1];

        rootContainer = new FrameLayout(ctx);

        // 1. 100% Full-Bleed Immersive ColorOS Floating Card (zero black top/bottom bars!)
        videoCard = new FrameLayout(ctx);
        videoCard.setElevation(dp(ctx, 22));
        videoCard.setBackgroundColor(0xFF060B16);
        videoCard.setClipToOutline(true);
        videoCard.setOutlineProvider(new ViewOutlineProvider() {
            @Override
            public void getOutline(View view, Outline outline) {
                outline.setRoundRect(0, 0, view.getWidth(), view.getHeight(), dp(ctx, CARD_CORNER_DP));
            }
        });

        // 1a) Edge-to-Edge Full-Bleed Video Surface (fills 100% of videoCard!)
        videoSurfaceBox = new FrameLayout(ctx);
        videoSurfaceBox.setBackgroundColor(0xFF060B16);

        textureView = new TextureView(ctx);
        textureView.setLayoutParams(new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        textureView.setSurfaceTextureListener(new TextureView.SurfaceTextureListener() {
            @Override
            public void onSurfaceTextureAvailable(SurfaceTexture surface, int width, int height) {
                synchronized (RENDER_LOCK) {
                    if (activeSurface != null) {
                        try {
                            activeSurface.release();
                        } catch (Throwable ignored) {
                        }
                    }
                    activeSurface = new Surface(surface);
                }
                applyTextureViewportTransform();
                long h = viewerHandle;
                if (h != 0) {
                    NativeBridge.viewerRequestIdr(h);
                }
            }

            @Override
            public void onSurfaceTextureSizeChanged(SurfaceTexture surface, int width, int height) {
                applyTextureViewportTransform();
            }

            @Override
            public boolean onSurfaceTextureDestroyed(SurfaceTexture surface) {
                synchronized (RENDER_LOCK) {
                    releaseDecoderLocked();
                    if (activeSurface != null) {
                        try {
                            activeSurface.release();
                        } catch (Throwable ignored) {
                        }
                        activeSurface = null;
                    }
                }
                return true;
            }

            @Override
            public void onSurfaceTextureUpdated(SurfaceTexture surface) {
            }
        });
        videoSurfaceBox.addView(textureView);

        // Refined Loading Placeholder
        placeholderContainer = new LinearLayout(ctx);
        placeholderContainer.setOrientation(LinearLayout.VERTICAL);
        placeholderContainer.setGravity(Gravity.CENTER);
        placeholderContainer.setPadding(dp(ctx, 16), dp(ctx, 16), dp(ctx, 16), dp(ctx, 16));
        placeholderContainer.setBackgroundColor(0xFF0E1015);

        ProgressBar spinner = new ProgressBar(ctx);
        spinner.setIndeterminate(true);
        spinner.setIndeterminateTintList(ColorStateList.valueOf(0xFF38BDF8));
        LinearLayout.LayoutParams spinLp = new LinearLayout.LayoutParams(dp(ctx, 26), dp(ctx, 26));
        spinLp.bottomMargin = dp(ctx, 10);
        placeholderContainer.addView(spinner, spinLp);

        placeholderTitle = new TextView(ctx);
        placeholderTitle.setText(activeLabel);
        placeholderTitle.setTextColor(0xFFF1F5F9);
        placeholderTitle.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f);
        placeholderTitle.setTypeface(Typeface.DEFAULT_BOLD);
        placeholderTitle.setSingleLine(true);
        placeholderTitle.setEllipsize(TextUtils.TruncateAt.END);
        placeholderTitle.setGravity(Gravity.CENTER);
        LinearLayout.LayoutParams ptLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        ptLp.bottomMargin = dp(ctx, 3);
        placeholderContainer.addView(placeholderTitle, ptLp);

        placeholderView = new TextView(ctx);
        placeholderView.setText("正在连接虚拟屏...");
        placeholderView.setTextColor(0xFF94A3B8);
        placeholderView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10f);
        placeholderView.setGravity(Gravity.CENTER);
        placeholderContainer.addView(placeholderView, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT));
        videoSurfaceBox.addView(placeholderContainer, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));

        // Agent Gesture Visualization Layer (aligned 1:1 with full-bleed video!)
        gestureCanvas = new AgentGestureOverlay.GestureCanvasView(ctx, true);
        gestureCanvas.setLayoutParams(new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        videoSurfaceBox.addView(gestureCanvas);

        installVideoTouchListener(videoSurfaceBox, ctx);
        videoCard.addView(videoSurfaceBox, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));

        // 1b) Immersive Top-Center Floating `•••` Pill (does NOT block app's top-left/top-right buttons!)
        FrameLayout topGrabberZone = new FrameLayout(ctx);
        FrameLayout topDotsCapsule = new FrameLayout(ctx);
        GradientDrawable dotsCapBg = new GradientDrawable();
        dotsCapBg.setColor(0x52000000);
        dotsCapBg.setCornerRadius(dp(ctx, 8));
        topDotsCapsule.setBackground(dotsCapBg);

        topMenuDotsIcon = new PipIconView(ctx, PipIconView.ICON_MORE, 0xF0FFFFFF);
        topDotsCapsule.addView(topMenuDotsIcon, new FrameLayout.LayoutParams(
                dp(ctx, 20), dp(ctx, 20), Gravity.CENTER));
        FrameLayout.LayoutParams capLp = new FrameLayout.LayoutParams(
                dp(ctx, 36), dp(ctx, 15), Gravity.TOP | Gravity.CENTER_HORIZONTAL);
        capLp.topMargin = dp(ctx, 5);
        topGrabberZone.addView(topDotsCapsule, capLp);

        installTopGrabberListener(topGrabberZone, ctx);
        videoCard.addView(topGrabberZone, new FrameLayout.LayoutParams(
                dp(ctx, 92), dp(ctx, 26), Gravity.TOP | Gravity.CENTER_HORIZONTAL));

        // Floating Translucent Toast Pill (cleanly below floating `•••` pill)
        toastPillView = new TextView(ctx);
        toastPillView.setTextColor(0xFFE0F2FE);
        toastPillView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10f);
        toastPillView.setTypeface(Typeface.create(Typeface.DEFAULT, Typeface.BOLD));
        toastPillView.setSingleLine(true);
        toastPillView.setEllipsize(TextUtils.TruncateAt.END);
        toastPillView.setPadding(dp(ctx, 10), dp(ctx, 4.5f), dp(ctx, 10), dp(ctx, 4.5f));
        GradientDrawable toastBg = new GradientDrawable();
        toastBg.setColor(0xDE161920);
        toastBg.setCornerRadius(dp(ctx, 13));
        toastBg.setStroke(dp(ctx, 0.9f), 0x7038BDF8);
        toastPillView.setBackground(toastBg);
        toastPillView.setElevation(dp(ctx, 8));
        toastPillView.setVisibility(View.GONE);
        FrameLayout.LayoutParams toastLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP | Gravity.CENTER_HORIZONTAL);
        toastLp.topMargin = dp(ctx, 26);
        toastLp.leftMargin = dp(ctx, 10);
        toastLp.rightMargin = dp(ctx, 10);
        videoCard.addView(toastPillView, toastLp);

        // Native ColorOS Top-Center Floating Dropdown Menu (pops cleanly under `•••`)
        centerMenuCard = buildCenterDropdownMenu(ctx);
        centerMenuCard.setVisibility(View.GONE);
        FrameLayout.LayoutParams menuLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP | Gravity.CENTER_HORIZONTAL);
        menuLp.topMargin = dp(ctx, 25);
        menuLp.leftMargin = dp(ctx, 6);
        menuLp.rightMargin = dp(ctx, 6);
        videoCard.addView(centerMenuCard, menuLp);

        // Left / Right Invisible Freeform Width Resize Strips
        leftEdgeHandle = makeEdgeResizeStrip(ctx);
        installFreeResizeListener(leftEdgeHandle, ctx, RESIZE_LEFT, null);
        FrameLayout.LayoutParams leLp = new FrameLayout.LayoutParams(
                dp(ctx, 12), FrameLayout.LayoutParams.MATCH_PARENT, Gravity.START);
        leLp.topMargin = dp(ctx, 28);
        leLp.bottomMargin = dp(ctx, 32);
        videoCard.addView(leftEdgeHandle, leLp);

        rightEdgeHandle = makeEdgeResizeStrip(ctx);
        installFreeResizeListener(rightEdgeHandle, ctx, RESIZE_RIGHT, null);
        FrameLayout.LayoutParams reLp = new FrameLayout.LayoutParams(
                dp(ctx, 12), FrameLayout.LayoutParams.MATCH_PARENT, Gravity.END);
        reLp.topMargin = dp(ctx, 28);
        reLp.bottomMargin = dp(ctx, 32);
        videoCard.addView(rightEdgeHandle, reLp);

        // 1c) Immersive Bottom-Center Pull-Down Bar (zero opaque chin; quick tap passes through to app!)
        bottomPullZone = new FrameLayout(ctx);
        bottomPullPill = new View(ctx);
        bottomPullPillBg = new GradientDrawable();
        bottomPullPillBg.setColor(0xB8FFFFFF);
        bottomPullPillBg.setCornerRadius(dp(ctx, 2));
        bottomPullPillBg.setStroke(Math.max(1, dp(ctx, 0.6f)), 0x4D000000);
        bottomPullPill.setBackground(bottomPullPillBg);
        FrameLayout.LayoutParams bpPillLp = new FrameLayout.LayoutParams(
                dp(ctx, 36), dp(ctx, 3.4f), Gravity.BOTTOM | Gravity.CENTER_HORIZONTAL);
        bpPillLp.bottomMargin = dp(ctx, 5);
        bottomPullZone.addView(bottomPullPill, bpPillLp);
        installBottomPullExpandListener(bottomPullZone, ctx);
        FrameLayout.LayoutParams bpLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, dp(ctx, 18), Gravity.BOTTOM);
        bpLp.leftMargin = dp(ctx, 36);
        bpLp.rightMargin = dp(ctx, 36);
        videoCard.addView(bottomPullZone, bpLp);

        // Subtle Bottom-Left & Bottom-Right Concentric Corner Resize Handles (双击恢复原比例)
        leftResizeHandle = new CornerResizeHandleView(ctx, false);
        installFreeResizeListener(leftResizeHandle, ctx, RESIZE_LEFT | RESIZE_BOTTOM, leftResizeHandle);
        videoCard.addView(leftResizeHandle, new FrameLayout.LayoutParams(
                dp(ctx, 32), dp(ctx, 32), Gravity.BOTTOM | Gravity.START));

        rightResizeHandle = new CornerResizeHandleView(ctx, true);
        installFreeResizeListener(rightResizeHandle, ctx, RESIZE_RIGHT | RESIZE_BOTTOM, rightResizeHandle);
        videoCard.addView(rightResizeHandle, new FrameLayout.LayoutParams(
                dp(ctx, 32), dp(ctx, 32), Gravity.BOTTOM | Gravity.END));

        // Hairline Glass Rim Overlay (above entire rounded card for crisp native edge)
        View borderOverlay = new View(ctx);
        cardBorderDrawable = new GradientDrawable();
        cardBorderDrawable.setColor(0x00000000);
        cardBorderDrawable.setCornerRadius(dp(ctx, CARD_CORNER_DP));
        cardBorderDrawable.setStroke(dp(ctx, 1.0f), IDLE_RIM_COLOR);
        borderOverlay.setBackground(cardBorderDrawable);
        borderOverlay.setLayoutParams(new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        videoCard.addView(borderOverlay);

        rootContainer.addView(videoCard, new FrameLayout.LayoutParams(videoW, videoH));

        // 2. Sleek Frosted Edge Sidebar Handle (贴边侧条)
        edgeSidebar = new LinearLayout(ctx);
        edgeSidebar.setOrientation(LinearLayout.VERTICAL);
        edgeSidebar.setGravity(Gravity.CENTER);
        edgeSidebar.setElevation(dp(ctx, 14));
        edgeSidebar.setPadding(dp(ctx, 4), dp(ctx, 10), dp(ctx, 4), dp(ctx, 10));
        sidebarBgDrawable = new GradientDrawable();
        sidebarBgDrawable.setColor(0xE016181D);
        sidebarBgDrawable.setStroke(dp(ctx, 1), 0x6638BDF8);
        edgeSidebar.setBackground(sidebarBgDrawable);
        edgeSidebar.setVisibility(View.GONE);

        sidebarDot = new View(ctx);
        GradientDrawable sDotBg = new GradientDrawable();
        sDotBg.setShape(GradientDrawable.OVAL);
        sDotBg.setColor(0xFF22C55E);
        sidebarDot.setBackground(sDotBg);
        LinearLayout.LayoutParams sDotLp = new LinearLayout.LayoutParams(dp(ctx, 6), dp(ctx, 6));
        sDotLp.bottomMargin = dp(ctx, 8);
        edgeSidebar.addView(sidebarDot, sDotLp);

        sidebarChevronIcon = new PipIconView(ctx, PipIconView.ICON_CHEVRON_LEFT, 0xFFE2E8F0);
        sidebarChevronIcon.setStrokeRatio(2.3f);
        LinearLayout.LayoutParams chevLp = new LinearLayout.LayoutParams(dp(ctx, 14), dp(ctx, 14));
        chevLp.bottomMargin = dp(ctx, 7);
        edgeSidebar.addView(sidebarChevronIcon, chevLp);

        sidebarMuteIcon = new PipIconView(ctx, PipIconView.ICON_VOLUME_OFF, 0xFFFCD34D);
        sidebarMuteIcon.setStrokeRatio(2.1f);
        edgeSidebar.addView(sidebarMuteIcon, new LinearLayout.LayoutParams(dp(ctx, 12), dp(ctx, 12)));

        installSidebarGestureListener(edgeSidebar, ctx);
        rootContainer.addView(edgeSidebar, new FrameLayout.LayoutParams(dp(ctx, 24), dp(ctx, 92)));

        windowParams = new WindowManager.LayoutParams(
                WindowManager.LayoutParams.WRAP_CONTENT,
                WindowManager.LayoutParams.WRAP_CONTENT,
                windowType,
                WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                        | WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN
                        | WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS
                        | WindowManager.LayoutParams.FLAG_HARDWARE_ACCELERATED,
                PixelFormat.TRANSLUCENT);
        windowParams.gravity = Gravity.TOP | Gravity.START;
        if (savedExpandedX == Integer.MIN_VALUE || savedExpandedY == Integer.MIN_VALUE) {
            savedExpandedX = Math.max(dp(ctx, 8), dm.widthPixels - videoW - dp(ctx, 12));
            savedExpandedY = Math.max(dp(ctx, 76), (int) (dm.heightPixels * 0.14f));
        }
        windowParams.x = clampExpandedX(ctx, dm, savedExpandedX, videoW);
        windowParams.y = clampY(ctx, dm, savedExpandedY, videoH);

        updateRailButtons();
        windowManager.addView(rootContainer, windowParams);
        videoCard.post(VirtualDisplayPipOverlay::applyTextureViewportTransform);
    }

    /**
     * 核心 GPU 无拉伸矩阵变换：将固定分辨率虚拟屏（如 1088×2400）无畸变映射到任意自由尺寸的 videoCard，
     * 同时把精确视口矩形同步给手势可视化画布与直控触控反算逻辑。
     */
    private static void applyTextureViewportTransform() {
        View targetBox = videoSurfaceBox != null ? videoSurfaceBox : videoCard;
        if (textureView == null || targetBox == null) {
            return;
        }
        float cardW = targetBox.getWidth();
        float cardH = targetBox.getHeight();
        if (cardW <= 1f || cardH <= 1f) {
            if (videoCard != null) {
                FrameLayout.LayoutParams lp = (FrameLayout.LayoutParams) videoCard.getLayoutParams();
                if (lp != null && lp.width > 1 && lp.height > 1) {
                    int chromeH = dp(videoCard.getContext(), CHROME_HEIGHT_DP);
                    cardW = lp.width;
                    cardH = Math.max(1f, lp.height - chromeH);
                } else {
                    return;
                }
            } else {
                return;
            }
        }
        float srcW = vdWidth > 0 ? (float) vdWidth : 1088f;
        float srcH = vdHeight > 0 ? (float) vdHeight : 2400f;

        float scale = fillCropMode
                ? Math.max(cardW / srcW, cardH / srcH)
                : Math.min(cardW / srcW, cardH / srcH);
        float drawW = srcW * scale;
        float drawH = srcH * scale;

        float ox;
        float oy;
        if (drawW > cardW + 0.5f) {
            // 裁切宽度超出窗口时，围绕当前关注点（如 AI 操作落点）居中并钳位在合法范围
            float desiredOx = cardW * 0.5f - focusNormX * drawW;
            ox = Math.max(cardW - drawW, Math.min(0f, desiredOx));
        } else {
            ox = (cardW - drawW) * 0.5f;
        }
        if (drawH > cardH + 0.5f) {
            float desiredOy = cardH * 0.5f - focusNormY * drawH;
            oy = Math.max(cardH - drawH, Math.min(0f, desiredOy));
        } else {
            oy = (cardH - drawH) * 0.5f;
        }

        vpOriginX = ox;
        vpOriginY = oy;
        vpDrawW = drawW;
        vpDrawH = drawH;

        Matrix m = new Matrix();
        m.setScale(drawW / cardW, drawH / cardH);
        m.postTranslate(ox, oy);
        textureView.setTransform(m);

        if (gestureCanvas != null) {
            gestureCanvas.setViewportRect(ox, oy, drawW, drawH);
        }
    }

    private static View makeEdgeResizeStrip(Context ctx) {
        // 隐形全高/全宽触控调节条，零视觉遮挡，拖动时卡片高亮青色光晕边框并实时提示尺寸
        return new View(ctx);
    }

    private static void toggleMuteFromUi() {
        final boolean nextMuted = !audioMuted;
        audioMuted = nextMuted;
        updateRailButtons();
        showToastPillOnMain(nextMuted ? "已静音虚拟屏应用" : "已恢复虚拟屏声音", 1600L);
        ActionBridge b = actionBridge;
        String p = activePkg;
        int did = activeDisplayId;
        if (b != null && did > 0) {
            ensureIoExecutor().execute(() -> b.onSetVirtualMuted(p, did, nextMuted));
        }
    }

    private static void bringToMainFromUi() {
        ActionBridge b = actionBridge;
        String p = activePkg;
        int did = activeDisplayId;
        hideOnMain();
        if (b != null && did > 0) {
            ensureIoExecutor().execute(() -> b.onBringToMain(p, did));
        }
    }

    private static void closeVirtualFromUi() {
        ActionBridge b = actionBridge;
        String p = activePkg;
        int did = activeDisplayId;
        hideOnMain();
        if (b != null && did > 0) {
            ensureIoExecutor().execute(() -> b.onCloseVirtual(p, did));
        }
    }

    private static LinearLayout buildCenterDropdownMenu(Context ctx) {
        LinearLayout card = new LinearLayout(ctx);
        card.setOrientation(LinearLayout.VERTICAL);
        card.setGravity(Gravity.CENTER_HORIZONTAL);
        card.setClickable(true);
        card.setFocusable(false);
        card.setElevation(dp(ctx, 18));
        card.setPadding(dp(ctx, 7), dp(ctx, 7), dp(ctx, 7), dp(ctx, 7));
        GradientDrawable cardBg = new GradientDrawable();
        cardBg.setColor(0xF21C2028);
        cardBg.setCornerRadius(dp(ctx, 16));
        cardBg.setStroke(dp(ctx, 0.8f), 0x2EFFFFFF);
        card.setBackground(cardBg);

        // Row 1 (Primary window actions): 静音 / 全屏 / 贴边 / 关闭
        LinearLayout row1 = new LinearLayout(ctx);
        row1.setOrientation(LinearLayout.HORIZONTAL);
        row1.setGravity(Gravity.CENTER);

        MenuButton muteBtn = makeMenuActionBtn(
                ctx, PipIconView.ICON_VOLUME_OFF, "静音", 0x38F59E0B, 0xFFFDE68A);
        muteBtn.view.setOnClickListener(v -> {
            bumpSideRailTimer();
            toggleMuteFromUi();
        });
        menuMuteBtn = muteBtn;
        row1.addView(muteBtn.view, makeMenuItemLp(ctx, false));

        MenuButton fullBtn = makeMenuActionBtn(
                ctx, PipIconView.ICON_EXPAND_MAIN, "全屏", 0x2822C55E, 0xFF86EFAC);
        fullBtn.view.setOnClickListener(v -> bringToMainFromUi());
        row1.addView(fullBtn.view, makeMenuItemLp(ctx, true));

        MenuButton dockBtn = makeMenuActionBtn(
                ctx, PipIconView.ICON_DOCK_RIGHT, "贴边", 0x16FFFFFF, 0xFFE2E8F0);
        dockBtn.view.setOnClickListener(v -> dockToEdgeOnMain(ctx, decideDockLeft(ctx, null)));
        menuDockBtn = dockBtn;
        row1.addView(dockBtn.view, makeMenuItemLp(ctx, true));

        MenuButton closeBtn = makeMenuActionBtn(
                ctx, PipIconView.ICON_CLOSE, "关闭", 0x2AF43F5E, 0xFFFDA4AF);
        closeBtn.view.setOnClickListener(v -> closeVirtualFromUi());
        row1.addView(closeBtn.view, makeMenuItemLp(ctx, true));

        card.addView(row1, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT));

        // Subtle Divider
        View divider = new View(ctx);
        divider.setBackgroundColor(0x1EFFFFFF);
        LinearLayout.LayoutParams divLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, Math.max(1, dp(ctx, 0.7f)));
        divLp.topMargin = dp(ctx, 6);
        divLp.bottomMargin = dp(ctx, 6);
        divLp.leftMargin = dp(ctx, 6);
        divLp.rightMargin = dp(ctx, 6);
        card.addView(divider, divLp);

        // Row 2 (Navigation & view modes): 返回 / 直控 / 铺满
        LinearLayout row2 = new LinearLayout(ctx);
        row2.setOrientation(LinearLayout.HORIZONTAL);
        row2.setGravity(Gravity.CENTER);

        MenuButton backBtn = makeMenuActionBtn(
                ctx, PipIconView.ICON_BACK, "返回", 0x16FFFFFF, 0xFFF1F5F9);
        backBtn.view.setOnClickListener(v -> {
            bumpSideRailTimer();
            ActionBridge b = actionBridge;
            int did = activeDisplayId;
            if (b != null && did > 0) {
                ensureIoExecutor().execute(() -> b.onSendBackKey(did));
            }
        });
        row2.addView(backBtn.view, makeMenuItemLp(ctx, false));

        MenuButton modeBtn = makeMenuActionBtn(
                ctx, PipIconView.ICON_TOUCH, "直控", 0x3438BDF8, 0xFF7DD3FC);
        modeBtn.view.setOnClickListener(v -> {
            bumpSideRailTimer();
            interactive = !interactive;
            updateRailButtons();
            showToastPillOnMain(interactive ? "画面直控已开启" : "仅看模式 · 拖画面移动", 1800L);
        });
        menuModeBtn = modeBtn;
        row2.addView(modeBtn.view, makeMenuItemLp(ctx, true));

        MenuButton fillBtn = makeMenuActionBtn(
                ctx, PipIconView.ICON_FILL_CROP, "铺满", 0x2E38BDF8, 0xFF7DD3FC);
        fillBtn.view.setOnClickListener(v -> {
            bumpSideRailTimer();
            fillCropMode = !fillCropMode;
            updateRailButtons();
            applyTextureViewportTransform();
            showToastPillOnMain(fillCropMode ? "铺满显示 · 自动追焦 AI 操作" : "完整显示 · 整块虚拟屏不裁切", 1800L);
        });
        menuFillBtn = fillBtn;
        row2.addView(fillBtn.view, makeMenuItemLp(ctx, true));

        card.addView(row2, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT));

        return card;
    }

    private static void toggleSideRailOnMain(Context ctx) {
        if (docked || windowParams == null || windowManager == null || rootContainer == null) {
            return;
        }
        if (sideRailVisible) {
            hideSideRailLocked(ctx, true);
        } else {
            showSideRailLocked(ctx);
        }
    }

    private static void showSideRailLocked(Context ctx) {
        if (sideRailVisible || docked || centerMenuCard == null) {
            return;
        }
        sideRailVisible = true;
        bumpSideRailTimer();
        updateRailButtons();
        float targetScale = 1f;
        if (videoCard != null && videoCard.getWidth() > 0) {
            int maxAvail = Math.max(dp(ctx, 96), videoCard.getWidth() - dp(ctx, 12));
            int naturalW = dp(ctx, 178);
            if (maxAvail < naturalW) {
                targetScale = Math.max(0.68f, (float) maxAvail / (float) naturalW);
            }
        }
        centerMenuCard.animate().cancel();
        centerMenuCard.setVisibility(View.VISIBLE);
        centerMenuCard.bringToFront();
        centerMenuCard.requestLayout();
        centerMenuCard.setAlpha(0f);
        centerMenuCard.setScaleX(targetScale * 0.90f);
        centerMenuCard.setScaleY(targetScale * 0.90f);
        centerMenuCard.setTranslationY(-dp(ctx, 6));
        centerMenuCard.animate()
                .alpha(1f)
                .scaleX(targetScale)
                .scaleY(targetScale)
                .translationY(0f)
                .setDuration(155L)
                .setInterpolator(new DecelerateInterpolator())
                .start();
    }

    private static void hideSideRailLocked(Context ctx, boolean updateLayout) {
        if (!sideRailVisible) {
            return;
        }
        sideRailVisible = false;
        sideRailHideAtMs = 0L;
        updateRailButtons();
        if (centerMenuCard != null) {
            centerMenuCard.animate().cancel();
            if (updateLayout && centerMenuCard.getVisibility() == View.VISIBLE) {
                final LinearLayout menu = centerMenuCard;
                menu.animate()
                        .alpha(0f)
                        .scaleX(0.93f)
                        .scaleY(0.93f)
                        .translationY(-dp(ctx, 4))
                        .setDuration(110L)
                        .withEndAction(() -> {
                            if (!sideRailVisible) {
                                menu.setVisibility(View.GONE);
                                menu.setAlpha(1f);
                                menu.setScaleX(1f);
                                menu.setScaleY(1f);
                                menu.setTranslationY(0f);
                            }
                        })
                        .start();
            } else {
                centerMenuCard.setVisibility(View.GONE);
            }
        }
    }

    private static void bumpSideRailTimer() {
        sideRailHideAtMs = System.currentTimeMillis() + SIDE_RAIL_AUTO_HIDE_MS;
    }

    private static int currentVideoCardLeftX() {
        return windowParams != null ? windowParams.x : 0;
    }

    private static void applyModeVisibility() {
        if (videoCard != null) {
            videoCard.setVisibility(docked ? View.GONE : View.VISIBLE);
        }
        if (edgeSidebar != null) {
            edgeSidebar.setVisibility(docked ? View.VISIBLE : View.GONE);
        }
    }

    /**
     * 底部居中双向手势（ColorOS 系统级悬浮窗交互）：
     * - 下拉达到阈值 -> 弹性微放大并提示「松手放大至主屏」，松手无缝切回物理主屏；
     * - 上滑达到阈值 -> 弹性微缩小上浮并提示「松手收起隐藏」，松手平滑收起为贴边侧条；
     * - 轻点 -> 自动透传点击到虚拟屏应用对应坐标，不与底栏按钮冲突。
     */
    private static void installBottomPullExpandListener(View zone, Context ctx) {
        final float[] st = new float[5]; // [0]=startRawX, [1]=startRawY, [2]=dragging, [3]=readyMode (1=expand,-1=hide), [4]=startLocalX
        final float tapSlop = dp(ctx, 6);
        final float expandThreshold = dp(ctx, 48);
        final float hideThreshold = dp(ctx, 44);
        zone.setOnTouchListener((v, event) -> {
            if (docked || activelyResizing || videoCard == null) {
                return false;
            }
            switch (event.getActionMasked()) {
                case MotionEvent.ACTION_DOWN:
                    hideSideRailLocked(ctx, true);
                    st[0] = event.getRawX();
                    st[1] = event.getRawY();
                    st[2] = 0f;
                    st[3] = 0f;
                    st[4] = event.getX();
                    pullExpandReady = false;
                    if (bottomPullPillBg != null) {
                        bottomPullPillBg.setColor(0xF0FFFFFF);
                    }
                    return true;
                case MotionEvent.ACTION_MOVE: {
                    float dy = event.getRawY() - st[1];
                    if (st[2] < 0.5f && Math.abs(dy) > tapSlop) {
                        st[2] = 1f;
                    }
                    if (st[2] < 0.5f) {
                        return true;
                    }
                    int nextMode;
                    if (dy >= 0f) {
                        float ratio = Math.min(1f, dy / expandThreshold);
                        videoCard.setScaleX(1f + 0.032f * ratio);
                        videoCard.setScaleY(1f + 0.032f * ratio);
                        videoCard.setTranslationY(Math.min(dp(ctx, 12), dy * 0.20f));
                        videoCard.setAlpha(1f);
                        nextMode = dy >= expandThreshold ? 1 : 0;
                    } else {
                        float pullUp = -dy;
                        float ratio = Math.min(1f, pullUp / hideThreshold);
                        videoCard.setScaleX(1f - 0.055f * ratio);
                        videoCard.setScaleY(1f - 0.055f * ratio);
                        videoCard.setTranslationY(-Math.min(dp(ctx, 18), pullUp * 0.26f));
                        videoCard.setAlpha(1f - 0.22f * ratio);
                        nextMode = pullUp >= hideThreshold ? -1 : 0;
                    }
                    int prevMode = Math.round(st[3]);
                    if (nextMode != prevMode) {
                        st[3] = nextMode;
                        pullExpandReady = nextMode != 0;
                        if (cardBorderDrawable != null) {
                            cardBorderDrawable.setStroke(
                                    dp(ctx, nextMode != 0 ? 1.8f : 1.0f),
                                    nextMode != 0 ? ACTIVE_RIM_COLOR : IDLE_RIM_COLOR);
                        }
                        if (bottomPullPillBg != null) {
                            bottomPullPillBg.setColor(nextMode != 0 ? 0xFF38BDF8 : 0xF0FFFFFF);
                        }
                        if (nextMode == 1) {
                            showToastPillOnMain("松手放大至主屏", 1500L);
                            try {
                                v.performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY);
                            } catch (Throwable ignored) {
                            }
                        } else if (nextMode == -1) {
                            showToastPillOnMain("松手收起隐藏", 1500L);
                            try {
                                v.performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY);
                            } catch (Throwable ignored) {
                            }
                        }
                    }
                    return true;
                }
                case MotionEvent.ACTION_UP:
                case MotionEvent.ACTION_CANCEL: {
                    int finalMode = event.getActionMasked() == MotionEvent.ACTION_UP ? Math.round(st[3]) : 0;
                    boolean wasTap = event.getActionMasked() == MotionEvent.ACTION_UP
                            && st[2] < 0.5f
                            && Math.hypot(event.getRawX() - st[0], event.getRawY() - st[1]) <= tapSlop;
                    st[3] = 0f;
                    pullExpandReady = false;
                    if (bottomPullPillBg != null) {
                        bottomPullPillBg.setColor(0xB8FFFFFF);
                    }
                    if (cardBorderDrawable != null) {
                        cardBorderDrawable.setStroke(dp(ctx, 1.0f), IDLE_RIM_COLOR);
                    }
                    if (finalMode == 1) {
                        final FrameLayout cardRef = videoCard;
                        cardRef.animate()
                                .scaleX(1.06f)
                                .scaleY(1.06f)
                                .alpha(0f)
                                .setDuration(110L)
                                .withEndAction(VirtualDisplayPipOverlay::bringToMainFromUi)
                                .start();
                    } else if (finalMode == -1) {
                        final FrameLayout cardRef = videoCard;
                        final boolean dockToLeft = decideDockLeft(ctx, null);
                        cardRef.animate()
                                .scaleX(0.86f)
                                .scaleY(0.86f)
                                .translationY(-dp(ctx, 26))
                                .alpha(0f)
                                .setDuration(130L)
                                .setInterpolator(new DecelerateInterpolator())
                                .withEndAction(() -> {
                                    cardRef.setScaleX(1f);
                                    cardRef.setScaleY(1f);
                                    cardRef.setTranslationY(0f);
                                    cardRef.setAlpha(1f);
                                    dockToEdgeOnMain(ctx, dockToLeft);
                                })
                                .start();
                    } else {
                        videoCard.animate()
                                .scaleX(1f)
                                .scaleY(1f)
                                .translationY(0f)
                                .alpha(1f)
                                .setDuration(140L)
                                .setInterpolator(new DecelerateInterpolator())
                                .start();
                        // 沉浸模式轻点底边不拦截：自动透传点击到应用底部对应坐标
                        if (wasTap && interactive && videoSurfaceBox != null) {
                            final long h = viewerHandle;
                            if (h != 0) {
                                float cardX = v.getLeft() + st[4];
                                float cardY = v.getTop() + event.getY();
                                float dw = vpDrawW > 1f ? vpDrawW : Math.max(1f, videoSurfaceBox.getWidth());
                                float dh = vpDrawH > 1f ? vpDrawH : Math.max(1f, videoSurfaceBox.getHeight());
                                float ox = vpDrawW > 1f ? vpOriginX : 0f;
                                float oy = vpDrawH > 1f ? vpOriginY : 0f;
                                float fx = Math.max(0f, Math.min(1f, (cardX - ox) / dw));
                                float fy = Math.max(0f, Math.min(1f, (cardY - oy) / dh));
                                final int normX = Math.max(0, Math.min(65535, Math.round(fx * 65535f)));
                                final int normY = Math.max(0, Math.min(65535, Math.round(fy * 65535f)));
                                if (gestureCanvas != null) {
                                    gestureCanvas.push(AgentGestureOverlay.makeUserTouch(fx, fy));
                                }
                                ensureIoExecutor().execute(() -> {
                                    if (viewerHandle == h) {
                                        NativeBridge.viewerSendPointer(h, normX, normY);
                                        NativeBridge.viewerSendButton(h, TouchInputController.BUTTON_LEFT, true);
                                        try {
                                            Thread.sleep(35L);
                                        } catch (InterruptedException ignored) {
                                            Thread.currentThread().interrupt();
                                        }
                                        if (viewerHandle == h) {
                                            NativeBridge.viewerSendButton(h, TouchInputController.BUTTON_LEFT, false);
                                        }
                                    }
                                });
                            }
                        }
                    }
                    return true;
                }
                default:
                    return true;
            }
        });
    }

    private static boolean decideDockLeft(Context ctx, String sideOpt) {
        if (sideOpt != null) {
            String s = sideOpt.trim().toLowerCase();
            if ("left".equals(s) || "l".equals(s)) return true;
            if ("right".equals(s) || "r".equals(s)) return false;
        }
        DisplayMetrics dm = ctx.getResources().getDisplayMetrics();
        int vidW = videoCard != null && videoCard.getWidth() > 0
                ? videoCard.getWidth()
                : computeVideoDimsPx(ctx, dm)[0];
        int centerX = currentVideoCardLeftX() + vidW / 2;
        return centerX < (dm.widthPixels / 2);
    }

    private static void dockToEdgeOnMain(Context ctx, boolean left) {
        if (rootContainer == null || windowParams == null || windowManager == null) {
            return;
        }
        DisplayMetrics dm = ctx.getResources().getDisplayMetrics();
        if (!docked) {
            int cardX = currentVideoCardLeftX();
            hideSideRailLocked(ctx, false);
            int vidW = videoCard != null && videoCard.getWidth() > 0
                    ? videoCard.getWidth() : computeVideoDimsPx(ctx, dm)[0];
            int vidH = videoCard != null && videoCard.getHeight() > 0
                    ? videoCard.getHeight() : computeVideoDimsPx(ctx, dm)[1];
            savedExpandedX = clampExpandedX(ctx, dm, cardX, vidW);
            savedExpandedY = windowParams.y;
            int targetCenterY = savedExpandedY + vidH / 2;
            savedSidebarY = clampY(ctx, dm, targetCenterY - dp(ctx, 46), dp(ctx, 92));
        }
        dockLeft = left;
        docked = true;
        edgeSnapReady = false;
        activelyResizing = false;
        stopStreamConnectionAsync();
        applyModeVisibility();
        applySidebarStyle(ctx);
        applyCurrentWindowGeometry(ctx);
    }

    private static void undockFromEdgeOnMain(Context ctx) {
        if (rootContainer == null || windowParams == null || windowManager == null) {
            return;
        }
        DisplayMetrics dm = ctx.getResources().getDisplayMetrics();
        int[] dims = computeVideoDimsPx(ctx, dm);
        int vidW = dims[0];
        int vidH = dims[1];

        savedSidebarY = windowParams.y;
        docked = false;
        edgeSnapReady = false;
        savedExpandedX = dockLeft
                ? dp(ctx, 10)
                : Math.max(dp(ctx, 10), dm.widthPixels - vidW - dp(ctx, 10));
        savedExpandedY = clampY(ctx, dm, savedSidebarY - vidH / 3, vidH);

        applyModeVisibility();
        updateRailButtons();
        applyCurrentWindowGeometry(ctx);

        if (placeholderContainer != null) {
            placeholderContainer.setVisibility(View.VISIBLE);
        }
        if (placeholderView != null) {
            placeholderView.setText("恢复画面中...");
        }
        if (activePort > 0) {
            startStreamConnection(activePort);
        }
    }

    private static void applySidebarStyle(Context ctx) {
        if (sidebarBgDrawable != null) {
            float r = dp(ctx, 14);
            float[] radii = dockLeft
                    ? new float[] { 0f, 0f, r, r, r, r, 0f, 0f }
                    : new float[] { r, r, 0f, 0f, 0f, 0f, r, r };
            sidebarBgDrawable.setCornerRadii(radii);
            sidebarBgDrawable.setStroke(dp(ctx, 1), 0x6638BDF8);
        }
        if (sidebarChevronIcon != null) {
            sidebarChevronIcon.setIcon(
                    dockLeft ? PipIconView.ICON_CHEVRON_RIGHT : PipIconView.ICON_CHEVRON_LEFT,
                    0xFFE2E8F0);
        }
        if (sidebarMuteIcon != null) {
            sidebarMuteIcon.setVisibility(audioMuted ? View.VISIBLE : View.GONE);
        }
        if (sidebarChevronIcon != null && sidebarChevronIcon.getLayoutParams() instanceof LinearLayout.LayoutParams) {
            LinearLayout.LayoutParams clp = (LinearLayout.LayoutParams) sidebarChevronIcon.getLayoutParams();
            clp.bottomMargin = audioMuted ? dp(ctx, 7) : 0;
            sidebarChevronIcon.setLayoutParams(clp);
        }
    }

    private static void applyCurrentWindowGeometry(Context ctx) {
        if (rootContainer == null || windowManager == null || windowParams == null) {
            return;
        }
        DisplayMetrics dm = ctx.getResources().getDisplayMetrics();
        if (docked) {
            int tabW = dp(ctx, 24);
            int tabH = dp(ctx, 92);
            applySidebarStyle(ctx);
            windowParams.x = dockLeft ? 0 : Math.max(0, dm.widthPixels - tabW);
            int y = savedSidebarY != Integer.MIN_VALUE ? savedSidebarY : (int) (dm.heightPixels * 0.36f);
            windowParams.y = clampY(ctx, dm, y, tabH);
            savedSidebarY = windowParams.y;
        } else if (videoCard != null) {
            int[] dims = computeVideoDimsPx(ctx, dm);
            int videoW = dims[0];
            int videoH = dims[1];

            FrameLayout.LayoutParams vcLp = (FrameLayout.LayoutParams) videoCard.getLayoutParams();
            vcLp.width = videoW;
            vcLp.height = videoH;
            videoCard.setLayoutParams(vcLp);

            int baseCardX = savedExpandedX != Integer.MIN_VALUE ? savedExpandedX : currentVideoCardLeftX();
            int baseY = savedExpandedY != Integer.MIN_VALUE ? savedExpandedY : windowParams.y;
            int clampedCardX = clampExpandedX(ctx, dm, baseCardX, videoW);
            windowParams.x = clampedCardX;
            windowParams.y = clampY(ctx, dm, baseY, videoH);
            savedExpandedX = clampedCardX;
            savedExpandedY = windowParams.y;
            videoCard.post(VirtualDisplayPipOverlay::applyTextureViewportTransform);
        }
        try {
            windowManager.updateViewLayout(rootContainer, windowParams);
        } catch (Throwable ignored) {
        }
    }

    private static void updateRailButtons() {
        // 1. Top centered `•••` icon tint
        if (topMenuDotsIcon != null) {
            topMenuDotsIcon.setTintColor(sideRailVisible ? 0xFF38BDF8 : 0xEBFFFFFF);
        }
        // 2. Docked sidebar mute indicator + vertical centering
        if (sidebarMuteIcon != null) {
            sidebarMuteIcon.setVisibility(audioMuted ? View.VISIBLE : View.GONE);
            if (sidebarChevronIcon != null && sidebarChevronIcon.getLayoutParams() instanceof LinearLayout.LayoutParams) {
                LinearLayout.LayoutParams clp = (LinearLayout.LayoutParams) sidebarChevronIcon.getLayoutParams();
                clp.bottomMargin = audioMuted ? dp(sidebarChevronIcon.getContext(), 7) : 0;
                sidebarChevronIcon.setLayoutParams(clp);
            }
        }
        // 3. Center dropdown menu live states
        if (menuModeBtn != null) {
            menuModeBtn.icon.setIcon(
                    interactive ? PipIconView.ICON_TOUCH : PipIconView.ICON_EYE,
                    interactive ? 0xFF7DD3FC : 0xFFCBD5E1);
            menuModeBtn.label.setText(interactive ? "直控" : "仅看");
            menuModeBtn.label.setTextColor(interactive ? 0xFFBAE6FD : 0xFFCBD5E1);
            menuModeBtn.bg.setColor(interactive ? 0x3438BDF8 : 0x16FFFFFF);
        }
        if (menuFillBtn != null) {
            menuFillBtn.icon.setIcon(
                    fillCropMode ? PipIconView.ICON_FILL_CROP : PipIconView.ICON_FIT_FULL,
                    fillCropMode ? 0xFF7DD3FC : 0xFFCBD5E1);
            menuFillBtn.label.setText(fillCropMode ? "铺满" : "完整");
            menuFillBtn.label.setTextColor(fillCropMode ? 0xFFBAE6FD : 0xFFCBD5E1);
            menuFillBtn.bg.setColor(fillCropMode ? 0x2E38BDF8 : 0x16FFFFFF);
        }
        if (menuMuteBtn != null) {
            menuMuteBtn.icon.setIcon(
                    audioMuted ? PipIconView.ICON_VOLUME_OFF : PipIconView.ICON_VOLUME_ON,
                    audioMuted ? 0xFFFDE68A : 0xFFCBD5E1);
            menuMuteBtn.label.setText(audioMuted ? "静音" : "声音");
            menuMuteBtn.label.setTextColor(audioMuted ? 0xFFFDE68A : 0xFFCBD5E1);
            menuMuteBtn.bg.setColor(audioMuted ? 0x38F59E0B : 0x16FFFFFF);
        }
        if (menuDockBtn != null && rootContainer != null) {
            boolean willDockLeft = decideDockLeft(rootContainer.getContext(), null);
            menuDockBtn.icon.setIcon(
                    willDockLeft ? PipIconView.ICON_DOCK_LEFT : PipIconView.ICON_DOCK_RIGHT,
                    0xFFE2E8F0);
        }
    }

    private static void showToastPillOnMain(String text, long durationMs) {
        if (toastPillView == null || text == null || text.trim().isEmpty()) {
            return;
        }
        boolean wasHidden = toastPillView.getVisibility() != View.VISIBLE;
        toastPillView.animate().cancel();
        toastPillView.setText(text.trim());
        toastPillView.setVisibility(View.VISIBLE);
        if (wasHidden) {
            toastPillView.setAlpha(0f);
            toastPillView.setTranslationY(-dp(toastPillView.getContext(), 4));
            toastPillView.animate()
                    .alpha(1f)
                    .translationY(0f)
                    .setDuration(140L)
                    .setInterpolator(new DecelerateInterpolator())
                    .start();
        } else {
            toastPillView.setAlpha(1f);
            toastPillView.setTranslationY(0f);
        }
        lastToastHideAtMs = System.currentTimeMillis() + Math.max(800L, durationMs);
    }

    /**
     * 5 处全方位自由调高宽手势（左/右边独立调宽、底边独立调高、双底角同时自由调宽+高）：
     * - 拖动中仅调整前端悬浮窗口与 TextureView GPU 视口矩阵，保持 60fps 零卡顿；
     * - 松手且比例变化 >= 5.5% 时，自动按 Agent 空闲保护锁（2.2s）安全触发底层 VirtualDisplay.resize 重排内容；
     * - 若 Agent 正在操作中，先挂起等待空闲后自动重排，绝不干扰 Agent 坐标命中；
     * - 双击任意底角一键恢复虚拟屏原生纵横比并同步恢复内容分辨率。
     */
    private static void installFreeResizeListener(
            View handle, Context ctx, int edgeMask, CornerResizeHandleView cornerArcOrNull) {
        // [0]=startRawX, [1]=startRawY, [2]=startW, [3]=startH, [4]=startCardX, [5]=curW, [6]=curH, [7]=moved
        final float[] rs = new float[8];
        final float tapSlop = dp(ctx, 6);
        handle.setOnTouchListener((v, event) -> {
            if (docked || windowParams == null || windowManager == null
                    || rootContainer == null || videoCard == null) {
                return false;
            }
            DisplayMetrics dm = ctx.getResources().getDisplayMetrics();
            int minW = dp(ctx, 108);
            int maxW = Math.max(minW + 20, (int) (dm.widthPixels * 0.92f));
            int minH = dp(ctx, 108);
            int maxH = Math.max(minH + 20, (int) (dm.heightPixels * 0.84f));

            switch (event.getActionMasked()) {
                case MotionEvent.ACTION_DOWN:
                    hideSideRailLocked(ctx, true);
                    activelyResizing = true;
                    if (cornerArcOrNull != null) {
                        cornerArcOrNull.setActive(true);
                    }
                    rs[0] = event.getRawX();
                    rs[1] = event.getRawY();
                    rs[2] = Math.max(minW, videoCard.getWidth());
                    rs[3] = Math.max(minH, videoCard.getHeight());
                    rs[4] = currentVideoCardLeftX();
                    rs[5] = rs[2];
                    rs[6] = rs[3];
                    rs[7] = 0f;
                    if (cardBorderDrawable != null) {
                        cardBorderDrawable.setStroke(dp(ctx, 1.8f), 0xE638BDF8);
                    }
                    return true;
                case MotionEvent.ACTION_MOVE: {
                    float dx = event.getRawX() - rs[0];
                    float dy = event.getRawY() - rs[1];
                    if (rs[7] < 0.5f && Math.hypot(dx, dy) > tapSlop) {
                        rs[7] = 1f;
                    }
                    if (rs[7] < 0.5f) {
                        return true;
                    }
                    int nextW = Math.round(rs[2]);
                    int nextH = Math.round(rs[3]);
                    int nextX = Math.round(rs[4]);

                    if ((edgeMask & RESIZE_RIGHT) != 0) {
                        nextW = Math.max(minW, Math.min(maxW, Math.round(rs[2] + dx)));
                    } else if ((edgeMask & RESIZE_LEFT) != 0) {
                        int rightEdge = Math.round(rs[4] + rs[2]);
                        int desiredW = Math.max(minW, Math.min(maxW, Math.round(rs[2] - dx)));
                        int desiredX = rightEdge - desiredW;
                        if (desiredX < dp(ctx, 4)) {
                            desiredX = dp(ctx, 4);
                            desiredW = Math.max(minW, Math.min(maxW, rightEdge - desiredX));
                        }
                        nextW = desiredW;
                        nextX = desiredX;
                    }
                    if ((edgeMask & RESIZE_BOTTOM) != 0) {
                        nextH = Math.max(minH, Math.min(maxH, Math.round(rs[3] + dy)));
                    }

                    nextX = Math.max(dp(ctx, 4), Math.min(dm.widthPixels - nextW - dp(ctx, 4), nextX));
                    int nextY = Math.min(windowParams.y, Math.max(dp(ctx, 28), dm.heightPixels - nextH - dp(ctx, 18)));

                    rs[5] = nextW;
                    rs[6] = nextH;

                    FrameLayout.LayoutParams vcLp = (FrameLayout.LayoutParams) videoCard.getLayoutParams();
                    vcLp.width = nextW;
                    vcLp.height = nextH;
                    videoCard.setLayoutParams(vcLp);

                    windowParams.x = nextX;
                    windowParams.y = nextY;
                    try {
                        windowManager.updateViewLayout(rootContainer, windowParams);
                    } catch (Throwable ignored) {
                    }
                    applyTextureViewportTransform();

                    int dpW = Math.round(nextW / dm.density);
                    int contentH = Math.max(dp(ctx, 80), nextH - dp(ctx, CHROME_HEIGHT_DP));
                    int dpH = Math.round(contentH / dm.density);
                    boolean willReflow = needsVirtualDisplayReflow(nextW, contentH);
                    showToastPillOnMain(
                            dpW + "×" + dpH + "dp · " + (willReflow ? "松手重排内容" : "等比缩放"),
                            1200L);
                    return true;
                }
                case MotionEvent.ACTION_UP:
                case MotionEvent.ACTION_CANCEL: {
                    activelyResizing = false;
                    if (cornerArcOrNull != null) {
                        cornerArcOrNull.setActive(false);
                    }
                    if (cardBorderDrawable != null) {
                        cardBorderDrawable.setStroke(dp(ctx, 1.0f), IDLE_RIM_COLOR);
                    }
                    int chromeH = dp(ctx, CHROME_HEIGHT_DP);
                    // 双击任意底角：一键还原虚拟屏原始比例并同步恢复内容分辨率
                    if (rs[7] < 0.5f && cornerArcOrNull != null) {
                        long now = System.currentTimeMillis();
                        if (now - lastCornerTapMs <= DOUBLE_TAP_WINDOW_MS) {
                            lastCornerTapMs = 0L;
                            float aspect = (origVdWidth > 0 && origVdHeight > 0)
                                    ? ((float) origVdHeight / (float) origVdWidth) : (2400f / 1088f);
                            int curW = Math.max(minW, Math.round(rs[2]));
                            int snapContentH = Math.round(curW * aspect);
                            int snapH = snapContentH + chromeH;
                            if (snapH > maxH) {
                                snapH = maxH;
                                snapContentH = Math.max(dp(ctx, 80), snapH - chromeH);
                                curW = Math.max(minW, Math.round(snapContentH / aspect));
                            }
                            currentSize = SIZE_CUSTOM;
                            customVideoW = curW;
                            customVideoH = snapH;
                            focusNormX = 0.5f;
                            focusNormY = 0.5f;
                            applyCurrentWindowGeometry(ctx);
                            if (origVdWidth > 0 && origVdHeight > 0
                                    && (Math.abs(vdWidth - origVdWidth) > 32 || Math.abs(vdHeight - origVdHeight) > 32)) {
                                scheduleVirtualReflow(activeDisplayId, origVdWidth, origVdHeight);
                            } else {
                                showToastPillOnMain("已还原原生比例", 1300L);
                            }
                        } else {
                            lastCornerTapMs = now;
                        }
                        return true;
                    }
                    int finalW = Math.max(minW, Math.round(rs[5]));
                    int finalH = Math.max(minH, Math.round(rs[6]));
                    int finalContentH = Math.max(dp(ctx, 80), finalH - chromeH);
                    currentSize = SIZE_CUSTOM;
                    customVideoW = finalW;
                    customVideoH = finalH;
                    savedExpandedX = windowParams.x;
                    savedExpandedY = windowParams.y;
                    videoCard.post(VirtualDisplayPipOverlay::applyTextureViewportTransform);
                    if (needsVirtualDisplayReflow(finalW, finalContentH)) {
                        int[] targetVd = computeTargetVirtualDims(finalW, finalContentH);
                        scheduleVirtualReflow(activeDisplayId, targetVd[0], targetVd[1]);
                    }
                    return true;
                }
                default:
                    return true;
            }
        });
    }

    private static boolean needsVirtualDisplayReflow(int viewW, int viewH) {
        if (viewW <= 0 || viewH <= 0 || vdWidth <= 0 || vdHeight <= 0) {
            return false;
        }
        float curAspect = (float) vdWidth / (float) vdHeight;
        float targetAspect = (float) viewW / (float) viewH;
        float relDiff = Math.abs(targetAspect - curAspect) / Math.max(0.01f, curAspect);
        return relDiff >= 0.055f;
    }

    private static int[] computeTargetVirtualDims(int viewW, int viewH) {
        float aspect = (float) viewW / Math.max(1f, (float) viewH);
        int reqW;
        int reqH;
        if (aspect >= 1f) {
            if (aspect <= 1.06f) {
                reqW = 1280;
                reqH = 1280;
            } else {
                reqH = 1088;
                reqW = Math.round(reqH * aspect);
                if (reqW > 1600) {
                    reqW = 1600;
                    reqH = Math.round(reqW / aspect);
                }
            }
        } else {
            reqW = 1088;
            reqH = Math.round(reqW / aspect);
            if (reqH > 2160) {
                reqH = 2160;
                reqW = Math.round(reqH * aspect);
            }
        }
        reqW = Math.max(544, Math.min(2160, ((reqW + 8) / 16) * 16));
        reqH = Math.max(544, Math.min(2160, ((reqH + 8) / 16) * 16));
        return new int[] { reqW, reqH };
    }

    private static void scheduleVirtualReflow(int displayId, int reqW, int reqH) {
        if (displayId <= 0 || reqW <= 0 || reqH <= 0) {
            return;
        }
        pendingReflowDisplayId = displayId;
        pendingReflowW = reqW;
        pendingReflowH = reqH;
        long quietElapsed = System.currentTimeMillis() - lastAgentTouchMs;
        if (quietElapsed < AGENT_BUSY_GUARD_MS) {
            showToastPillOnMain("AI 操作中 · 稍后自动重排", 2200L);
            return;
        }
        flushPendingVirtualReflowIfReady();
    }

    private static void flushPendingVirtualReflowIfReady() {
        if (!visible || docked || activelyResizing || reflowInFlight) {
            return;
        }
        final int did = pendingReflowDisplayId;
        final int reqW = pendingReflowW;
        final int reqH = pendingReflowH;
        if (did <= 0 || did != activeDisplayId || reqW <= 0 || reqH <= 0) {
            pendingReflowW = 0;
            pendingReflowH = 0;
            return;
        }
        if ((System.currentTimeMillis() - lastAgentTouchMs) < AGENT_BUSY_GUARD_MS) {
            return;
        }
        final ActionBridge b = actionBridge;
        if (b == null) {
            return;
        }
        pendingReflowW = 0;
        pendingReflowH = 0;
        reflowInFlight = true;
        showToastPillOnMain("重排内容 " + reqW + "×" + reqH + "...", 2200L);
        ensureIoExecutor().execute(() -> {
            try {
                int[] applied = b.onResizeVirtual(did, reqW, reqH);
                if (applied != null && applied.length >= 2 && applied[0] > 0 && applied[1] > 0) {
                    String note = null;
                    if (reqW > reqH && applied[0] <= applied[1]) {
                        note = "锁竖屏应用 · 最大宽幅 " + applied[0] + "×" + applied[1];
                    } else if (reqH > reqW && applied[0] >= applied[1]) {
                        note = "锁横屏应用 · 最大竖幅 " + applied[0] + "×" + applied[1];
                    }
                    onVirtualResized(did, applied[0], applied[1], note);
                }
            } finally {
                reflowInFlight = false;
            }
        });
    }

    private static void installTopGrabberListener(View grabberZone, Context ctx) {
        final float[] drag = new float[5];
        final float tapSlop = dp(ctx, 7);
        grabberZone.setOnTouchListener((v, event) -> {
            if (windowParams == null || windowManager == null || rootContainer == null || docked || activelyResizing) {
                return false;
            }
            DisplayMetrics dm = ctx.getResources().getDisplayMetrics();
            int vidW = videoCard != null && videoCard.getWidth() > 0
                    ? videoCard.getWidth() : computeVideoDimsPx(ctx, dm)[0];
            int vidH = videoCard != null && videoCard.getHeight() > 0
                    ? videoCard.getHeight() : computeVideoDimsPx(ctx, dm)[1];

            switch (event.getActionMasked()) {
                case MotionEvent.ACTION_DOWN:
                    drag[0] = event.getRawX();
                    drag[1] = event.getRawY();
                    drag[2] = currentVideoCardLeftX();
                    drag[3] = windowParams.y;
                    drag[4] = 0f;
                    edgeSnapReady = false;
                    return true;
                case MotionEvent.ACTION_MOVE: {
                    float dx = event.getRawX() - drag[0];
                    float dy = event.getRawY() - drag[1];
                    if (drag[4] < 0.5f && Math.hypot(dx, dy) > tapSlop) {
                        drag[4] = 1f;
                        hideSideRailLocked(ctx, true);
                    }
                    if (drag[4] < 0.5f) {
                        return true;
                    }
                    int rawNx = Math.round(drag[2] + dx);
                    int rawNy = Math.round(drag[3] + dy);
                    int minAllowX = -Math.round(vidW * 0.52f);
                    int maxAllowX = dm.widthPixels - Math.round(vidW * 0.48f);
                    int clampedX = Math.max(minAllowX, Math.min(rawNx, maxAllowX));
                    int clampedY = clampY(ctx, dm, rawNy, vidH);
                    windowParams.x = clampedX;
                    windowParams.y = clampedY;
                    boolean hitLeft = clampedX < -Math.round(vidW * 0.22f);
                    boolean hitRight = clampedX > (dm.widthPixels - Math.round(vidW * 0.78f));
                    boolean readyNow = hitLeft || hitRight;
                    if (readyNow != edgeSnapReady) {
                        edgeSnapReady = readyNow;
                        if (cardBorderDrawable != null) {
                            cardBorderDrawable.setStroke(
                                    dp(ctx, readyNow ? 1.8f : 1.2f),
                                    readyNow ? ACTIVE_RIM_COLOR : IDLE_RIM_COLOR);
                        }
                        if (readyNow) {
                            showToastPillOnMain("松手贴边收起", 1500L);
                        }
                    }
                    try {
                        windowManager.updateViewLayout(rootContainer, windowParams);
                    } catch (Throwable ignored) {
                    }
                    return true;
                }
                case MotionEvent.ACTION_UP:
                case MotionEvent.ACTION_CANCEL: {
                    if (drag[4] < 0.5f) {
                        long now = System.currentTimeMillis();
                        if (now - lastGrabberTapMs <= DOUBLE_TAP_WINDOW_MS) {
                            lastGrabberTapMs = 0L;
                            bringToMainFromUi();
                        } else {
                            lastGrabberTapMs = now;
                            toggleSideRailOnMain(ctx);
                        }
                        return true;
                    }
                    int x = windowParams.x;
                    boolean hitLeft = x < -Math.round(vidW * 0.22f);
                    boolean hitRight = x > (dm.widthPixels - Math.round(vidW * 0.78f));
                    if (hitLeft || hitRight) {
                        dockToEdgeOnMain(ctx, hitLeft);
                    } else {
                        edgeSnapReady = false;
                        if (cardBorderDrawable != null) {
                            cardBorderDrawable.setStroke(dp(ctx, 1.2f), IDLE_RIM_COLOR);
                        }
                        windowParams.x = clampExpandedX(ctx, dm, x, vidW);
                        savedExpandedX = windowParams.x;
                        savedExpandedY = windowParams.y;
                        try {
                            windowManager.updateViewLayout(rootContainer, windowParams);
                        } catch (Throwable ignored) {
                        }
                    }
                    return true;
                }
                default:
                    return true;
            }
        });
    }

    private static void installSidebarGestureListener(View sidebar, Context ctx) {
        final float[] st = new float[5];
        final float swipeThreshold = dp(ctx, 20);
        final float tapSlop = dp(ctx, 8);
        sidebar.setOnTouchListener((v, event) -> {
            if (!docked || windowParams == null || windowManager == null || rootContainer == null) {
                return false;
            }
            switch (event.getActionMasked()) {
                case MotionEvent.ACTION_DOWN:
                    st[0] = event.getRawX();
                    st[1] = event.getRawY();
                    st[2] = windowParams.y;
                    st[3] = 0f;
                    st[4] = 0f;
                    return true;
                case MotionEvent.ACTION_MOVE: {
                    if (st[4] > 0.5f) {
                        return true;
                    }
                    float dx = event.getRawX() - st[0];
                    float dy = event.getRawY() - st[1];
                    boolean inwardSwipe = dockLeft
                            ? (dx > swipeThreshold && Math.abs(dx) > Math.abs(dy) * 0.9f)
                            : (dx < -swipeThreshold && Math.abs(dx) > Math.abs(dy) * 0.9f);
                    if (inwardSwipe) {
                        st[4] = 1f;
                        undockFromEdgeOnMain(ctx);
                        return true;
                    }
                    if (Math.abs(dy) > tapSlop) {
                        st[3] = 1f;
                    }
                    if (st[3] > 0.5f) {
                        DisplayMetrics dm = ctx.getResources().getDisplayMetrics();
                        windowParams.y = clampY(ctx, dm, Math.round(st[2] + dy), dp(ctx, 92));
                        savedSidebarY = windowParams.y;
                        try {
                            windowManager.updateViewLayout(rootContainer, windowParams);
                        } catch (Throwable ignored) {
                        }
                    }
                    return true;
                }
                case MotionEvent.ACTION_UP:
                    if (st[4] < 0.5f && st[3] < 0.5f) {
                        undockFromEdgeOnMain(ctx);
                    }
                    return true;
                default:
                    return true;
            }
        });
    }

    private static void installVideoTouchListener(View videoArea, Context ctx) {
        final float[] drag = new float[5];
        final boolean[] pressedDown = new boolean[1];
        videoArea.setOnTouchListener((v, event) -> {
            if (activelyResizing) {
                return false;
            }
            if (!interactive) {
                DisplayMetrics dm = ctx.getResources().getDisplayMetrics();
                int vidW = videoCard != null && videoCard.getWidth() > 0 ? videoCard.getWidth() : computeVideoDimsPx(ctx, dm)[0];
                int vidH = videoCard != null && videoCard.getHeight() > 0 ? videoCard.getHeight() : computeVideoDimsPx(ctx, dm)[1];
                switch (event.getActionMasked()) {
                    case MotionEvent.ACTION_DOWN:
                        hideSideRailLocked(ctx, true);
                        drag[0] = event.getRawX();
                        drag[1] = event.getRawY();
                        drag[2] = currentVideoCardLeftX();
                        drag[3] = windowParams.y;
                        edgeSnapReady = false;
                        return true;
                    case MotionEvent.ACTION_MOVE: {
                        int rawNx = Math.round(drag[2] + (event.getRawX() - drag[0]));
                        int rawNy = Math.round(drag[3] + (event.getRawY() - drag[1]));
                        int clampedX = Math.max(-Math.round(vidW * 0.52f),
                                Math.min(dm.widthPixels - Math.round(vidW * 0.48f), rawNx));
                        windowParams.x = clampedX;
                        windowParams.y = clampY(ctx, dm, rawNy, vidH);
                        boolean readyNow = clampedX < -Math.round(vidW * 0.22f)
                                || clampedX > (dm.widthPixels - Math.round(vidW * 0.78f));
                        if (readyNow != edgeSnapReady) {
                            edgeSnapReady = readyNow;
                            if (cardBorderDrawable != null) {
                                cardBorderDrawable.setStroke(
                                        dp(ctx, readyNow ? 1.8f : 1.2f),
                                        readyNow ? ACTIVE_RIM_COLOR : IDLE_RIM_COLOR);
                            }
                            if (readyNow) showToastPillOnMain("松手贴边收起", 1500L);
                        }
                        try {
                            windowManager.updateViewLayout(rootContainer, windowParams);
                        } catch (Throwable ignored) {
                        }
                        return true;
                    }
                    case MotionEvent.ACTION_UP:
                    case MotionEvent.ACTION_CANCEL: {
                        int x = windowParams.x;
                        boolean hitLeft = x < -Math.round(vidW * 0.22f);
                        boolean hitRight = x > (dm.widthPixels - Math.round(vidW * 0.78f));
                        if (hitLeft || hitRight) {
                            dockToEdgeOnMain(ctx, hitLeft);
                        } else {
                            edgeSnapReady = false;
                            if (cardBorderDrawable != null) {
                                cardBorderDrawable.setStroke(dp(ctx, 1.2f), IDLE_RIM_COLOR);
                            }
                            windowParams.x = clampExpandedX(ctx, dm, x, vidW);
                            savedExpandedX = windowParams.x;
                            savedExpandedY = windowParams.y;
                            try {
                                windowManager.updateViewLayout(rootContainer, windowParams);
                            } catch (Throwable ignored) {
                            }
                        }
                        return true;
                    }
                    default:
                        return true;
                }
            }

            final long h = viewerHandle;
            if (h == 0) {
                return true;
            }
            float dw = vpDrawW > 1f ? vpDrawW : Math.max(1f, v.getWidth());
            float dh = vpDrawH > 1f ? vpDrawH : Math.max(1f, v.getHeight());
            float ox = vpDrawW > 1f ? vpOriginX : 0f;
            float oy = vpDrawH > 1f ? vpOriginY : 0f;
            final float fx = Math.max(0f, Math.min(1f, (event.getX() - ox) / dw));
            final float fy = Math.max(0f, Math.min(1f, (event.getY() - oy) / dh));
            final int normX = Math.max(0, Math.min(65535, Math.round(fx * 65535f)));
            final int normY = Math.max(0, Math.min(65535, Math.round(fy * 65535f)));

            switch (event.getActionMasked()) {
                case MotionEvent.ACTION_DOWN:
                    pressedDown[0] = true;
                    if (sideRailVisible) {
                        hideSideRailLocked(ctx, true);
                    }
                    if (gestureCanvas != null) {
                        gestureCanvas.push(AgentGestureOverlay.makeUserTouch(fx, fy));
                    }
                    ensureIoExecutor().execute(() -> {
                        if (viewerHandle == h) {
                            NativeBridge.viewerSendPointer(h, normX, normY);
                            NativeBridge.viewerSendButton(h, TouchInputController.BUTTON_LEFT, true);
                        }
                    });
                    return true;
                case MotionEvent.ACTION_MOVE:
                    if (pressedDown[0]) {
                        ensureIoExecutor().execute(() -> {
                            if (viewerHandle == h) {
                                NativeBridge.viewerSendPointer(h, normX, normY);
                            }
                        });
                    }
                    return true;
                case MotionEvent.ACTION_UP:
                case MotionEvent.ACTION_CANCEL:
                    if (pressedDown[0]) {
                        pressedDown[0] = false;
                        ensureIoExecutor().execute(() -> {
                            if (viewerHandle == h) {
                                NativeBridge.viewerSendPointer(h, normX, normY);
                                NativeBridge.viewerSendButton(h, TouchInputController.BUTTON_LEFT, false);
                            }
                        });
                    }
                    return true;
                default:
                    return true;
            }
        });
    }

    private static void startStreamConnection(int port) {
        final int myEpoch = EPOCH.incrementAndGet();
        stopPreviousStreamOnly();
        decodingActive = true;
        streamConnected = false;
        estimatedFps = 0;
        prevStatsTimeMs = 0L;
        prevStatsFrames = 0L;

        Thread t = new Thread(() -> runStreamSession(myEpoch, port), "moralink-pip-stream-" + port);
        t.setDaemon(true);
        synchronized (STATE_LOCK) {
            streamThread = t;
        }
        t.start();
    }

    private static void stopStreamConnectionAsync() {
        EPOCH.incrementAndGet();
        stopPreviousStreamOnly();
    }

    private static void stopPreviousStreamOnly() {
        decodingActive = false;
        streamConnected = false;
        final long oldHandle = viewerHandle;
        viewerHandle = 0;
        final Thread oldThread;
        synchronized (STATE_LOCK) {
            oldThread = streamThread;
            streamThread = null;
        }
        if (oldThread != null && oldThread != Thread.currentThread()) {
            oldThread.interrupt();
        }
        if (oldHandle != 0) {
            ensureIoExecutor().execute(() -> {
                if (oldThread != null && oldThread != Thread.currentThread()) {
                    try {
                        oldThread.join(450);
                    } catch (InterruptedException ignored) {
                        Thread.currentThread().interrupt();
                    }
                }
                try {
                    NativeBridge.viewerDestroy(oldHandle);
                } catch (Throwable ignored) {
                }
            });
        }
    }

    private static void runStreamSession(int myEpoch, int port) {
        String addr = "127.0.0.1:" + port;
        String[] errOut = new String[1];
        long h = 0;
        for (int attempt = 0; attempt < 3 && EPOCH.get() == myEpoch && decodingActive; attempt++) {
            errOut[0] = null;
            h = NativeBridge.viewerConnect(addr, 60, 8_000_000, 0, false, errOut);
            if (h != 0) {
                break;
            }
            try {
                Thread.sleep(220L);
            } catch (InterruptedException ignored) {
                Thread.currentThread().interrupt();
                return;
            }
        }
        if (h == 0 || EPOCH.get() != myEpoch || !decodingActive) {
            if (h != 0) {
                try {
                    NativeBridge.viewerDestroy(h);
                } catch (Throwable ignored) {
                }
            }
            if (EPOCH.get() == myEpoch && visible && !docked) {
                final String err = errOut[0] != null ? errOut[0] : "连接虚拟屏流失败";
                MAIN.post(() -> {
                    if (EPOCH.get() == myEpoch) {
                        if (placeholderContainer != null) {
                            placeholderContainer.setVisibility(View.VISIBLE);
                        }
                        if (placeholderView != null) {
                            placeholderView.setText(err);
                        }
                    }
                });
            }
            return;
        }

        viewerHandle = h;
        streamConnected = true;
        NativeBridge.viewerRequestIdr(h);
        MAIN.post(() -> {
            if (EPOCH.get() == myEpoch) {
                setDotColor(sidebarDot, 0xFF22C55E);
            }
        });

        ByteBuffer auBuf = ByteBuffer.allocateDirect(MAX_AU_BYTES);
        long[] meta = new long[6];
        MediaCodec.BufferInfo outInfo = new MediaCodec.BufferInfo();
        int inFlightFrames = 0;
        boolean firstFrameShown = false;

        try {
            while (EPOCH.get() == myEpoch && decodingActive && viewerHandle == h) {
                int popTimeoutMs = inFlightFrames > 0 ? 4 : 30;
                int len = NativeBridge.viewerPopVideo(h, auBuf, meta, popTimeoutMs);
                if (len == -1) {
                    streamConnected = false;
                    ActionBridge b = actionBridge;
                    int did = activeDisplayId;
                    boolean stillAlive = b != null && did > 0 && b.isVirtualSessionAlive(did);
                    if (!stillAlive && EPOCH.get() == myEpoch && visible) {
                        MAIN.post(() -> {
                            if (EPOCH.get() == myEpoch) {
                                hideOnMain();
                            }
                        });
                    } else if (stillAlive && EPOCH.get() == myEpoch && visible && !docked) {
                        final int reconnectPort = activePort;
                        MAIN.postDelayed(() -> {
                            if (EPOCH.get() == myEpoch && visible && !docked && viewerHandle == 0 && reconnectPort > 0) {
                                startStreamConnection(reconnectPort);
                            }
                        }, 300L);
                    }
                    break;
                }
                if (len <= 0) {
                    synchronized (RENDER_LOCK) {
                        if (decoder != null) {
                            int drained = drainDecoderOutputsLocked(
                                    decoder, outInfo, inFlightFrames > 0 ? 2_000 : 0);
                            inFlightFrames = Math.max(0, inFlightFrames - drained);
                        } else {
                            inFlightFrames = 0;
                        }
                    }
                    continue;
                }

                int frameId = (int) meta[0];
                long ptsUs = meta[1];
                int w = (int) meta[2];
                int hPx = (int) meta[3];
                int configGen = (int) meta[4];
                boolean isIdr = meta[5] != 0;

                if (w > 0 && hPx > 0 && (w != vdWidth || hPx != vdHeight)) {
                    vdWidth = w;
                    vdHeight = hPx;
                    MAIN.post(() -> {
                        if (EPOCH.get() == myEpoch && rootContainer != null && !docked && !activelyResizing) {
                            applyTextureViewportTransform();
                        }
                    });
                }

                long decStartNs = System.nanoTime();
                synchronized (RENDER_LOCK) {
                    if (activeSurface == null || !activeSurface.isValid()) {
                        releaseDecoderLocked();
                        inFlightFrames = 0;
                        continue;
                    }
                    if (decoder == null || codecConfigGen != configGen || codecW != w || codecH != hPx) {
                        if (!isIdr) {
                            requestIdrThrottled(h);
                            continue;
                        }
                        byte[] auBytes = new byte[len];
                        auBuf.position(0);
                        auBuf.limit(len);
                        auBuf.get(auBytes);
                        byte[][] csd = NativeBridge.extractSpsPps(auBytes);
                        if (csd == null || csd.length < 2) {
                            requestIdrThrottled(h);
                            continue;
                        }
                        releaseDecoderLocked();
                        inFlightFrames = 0;
                        try {
                            decoder = createAvcDecoder(w, hPx, csd[0], csd[1], activeSurface);
                            codecConfigGen = configGen;
                            codecW = w;
                            codecH = hPx;
                        } catch (Throwable t) {
                            Log.w(TAG, "PiP MediaCodec 初始化失败: " + t.getMessage());
                            requestIdrThrottled(h);
                            continue;
                        }
                    }

                    try {
                        int inIdx = decoder.dequeueInputBuffer(10_000);
                        if (inIdx >= 0) {
                            ByteBuffer inBuf = decoder.getInputBuffer(inIdx);
                            if (inBuf != null && inBuf.capacity() >= len) {
                                inBuf.clear();
                                auBuf.position(0);
                                auBuf.limit(len);
                                inBuf.put(auBuf);
                                int flags = isIdr ? MediaCodec.BUFFER_FLAG_KEY_FRAME : 0;
                                decoder.queueInputBuffer(inIdx, 0, len, ptsUs, flags);
                                inFlightFrames++;
                            } else {
                                decoder.queueInputBuffer(inIdx, 0, 0, 0, 0);
                            }
                        }
                        int drained = drainDecoderOutputsLocked(decoder, outInfo, 1_500);
                        inFlightFrames = Math.max(0, inFlightFrames - drained);
                        long decodeUs = Math.max(0L, (System.nanoTime() - decStartNs) / 1000L);
                        NativeBridge.viewerMarkDecoded(h, frameId, decodeUs);
                        if (drained > 0 && !firstFrameShown) {
                            firstFrameShown = true;
                            MAIN.post(() -> {
                                if (EPOCH.get() == myEpoch) {
                                    applyTextureViewportTransform();
                                    if (placeholderContainer != null) {
                                        placeholderContainer.setVisibility(View.GONE);
                                    }
                                }
                            });
                        }
                    } catch (Throwable t) {
                        releaseDecoderLocked();
                        inFlightFrames = 0;
                        requestIdrThrottled(h);
                    }
                }
            }
        } finally {
            synchronized (RENDER_LOCK) {
                releaseDecoderLocked();
            }
            if (viewerHandle == h) {
                viewerHandle = 0;
                streamConnected = false;
                try {
                    NativeBridge.viewerDestroy(h);
                } catch (Throwable ignored) {
                }
            }
        }
    }

    private static MediaCodec createAvcDecoder(
            int w, int h, byte[] sps, byte[] pps, Surface surface) throws IOException {
        String hwName = HostForegroundService.findHardwareCodecName(MediaFormat.MIMETYPE_VIDEO_AVC, false);
        MediaCodec codec = hwName != null
                ? MediaCodec.createByCodecName(hwName)
                : MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC);
        MediaFormat fmt = buildDecoderFormat(w, h, sps, pps, true);
        try {
            codec.configure(fmt, surface, null, 0);
            codec.start();
            return codec;
        } catch (Throwable firstErr) {
            try {
                codec.release();
            } catch (Throwable ignored) {
            }
            MediaCodec retry = hwName != null
                    ? MediaCodec.createByCodecName(hwName)
                    : MediaCodec.createDecoderByType(MediaFormat.MIMETYPE_VIDEO_AVC);
            MediaFormat fallback = buildDecoderFormat(w, h, sps, pps, false);
            retry.configure(fallback, surface, null, 0);
            retry.start();
            return retry;
        }
    }

    private static MediaFormat buildDecoderFormat(
            int w, int h, byte[] sps, byte[] pps, boolean withLowLatency) {
        MediaFormat fmt = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, w, h);
        fmt.setByteBuffer("csd-0", ByteBuffer.wrap(sps));
        fmt.setByteBuffer("csd-1", ByteBuffer.wrap(pps));
        if (withLowLatency) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                fmt.setInteger(MediaFormat.KEY_LOW_LATENCY, 1);
            }
            fmt.setInteger(MediaFormat.KEY_PRIORITY, 0);
        }
        return fmt;
    }

    private static int drainDecoderOutputsLocked(
            MediaCodec codec, MediaCodec.BufferInfo info, long firstTimeoutUs) {
        int drained = 0;
        long timeoutUs = firstTimeoutUs;
        while (true) {
            int outIdx = codec.dequeueOutputBuffer(info, timeoutUs);
            timeoutUs = 0;
            if (outIdx >= 0) {
                boolean render = (info.flags & MediaCodec.BUFFER_FLAG_CODEC_CONFIG) == 0 && info.size > 0;
                codec.releaseOutputBuffer(outIdx, render);
                if (render) {
                    drained++;
                }
            } else if (outIdx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                continue;
            } else {
                break;
            }
        }
        return drained;
    }

    private static void releaseDecoderLocked() {
        if (decoder != null) {
            try {
                decoder.stop();
            } catch (Throwable ignored) {
            }
            try {
                decoder.release();
            } catch (Throwable ignored) {
            }
            decoder = null;
        }
        codecConfigGen = -1;
        codecW = 0;
        codecH = 0;
    }

    private static void requestIdrThrottled(long handle) {
        long now = System.currentTimeMillis();
        if (now - lastIdrRequestMs >= 250L) {
            lastIdrRequestMs = now;
            NativeBridge.viewerRequestIdr(handle);
        }
    }

    private static final Runnable HUD_TICK = new Runnable() {
        @Override
        public void run() {
            if (!visible) {
                return;
            }
            long nowMs = System.currentTimeMillis();
            long h = viewerHandle;
            if (h != 0 && !docked) {
                long[] s = new long[13];
                if (NativeBridge.viewerStats(h, s)) {
                    long decoded = s[5];
                    if (prevStatsTimeMs > 0 && nowMs > prevStatsTimeMs) {
                        estimatedFps = Math.round(((decoded - prevStatsFrames) * 1000.0) / (nowMs - prevStatsTimeMs));
                    }
                    prevStatsFrames = decoded;
                    prevStatsTimeMs = nowMs;
                }
            } else if (!docked && h == 0 && activePort > 0 && (nowMs - lastDockedAliveCheckMs) >= 1800L) {
                lastDockedAliveCheckMs = nowMs;
                final int did = activeDisplayId;
                final int rPort = activePort;
                final ActionBridge b = actionBridge;
                if (b != null && did > 0) {
                    ensureIoExecutor().execute(() -> {
                        if (b.isVirtualSessionAlive(did)) {
                            MAIN.post(() -> {
                                if (visible && !docked && viewerHandle == 0 && activeDisplayId == did) {
                                    startStreamConnection(rPort);
                                }
                            });
                        } else {
                            hideIfDisplayMatches(did);
                        }
                    });
                }
            } else if (docked && (nowMs - lastDockedAliveCheckMs) >= 1800L) {
                lastDockedAliveCheckMs = nowMs;
                final int did = activeDisplayId;
                final ActionBridge b = actionBridge;
                if (b != null && did > 0) {
                    ensureIoExecutor().execute(() -> {
                        if (!b.isVirtualSessionAlive(did)) {
                            hideIfDisplayMatches(did);
                        }
                    });
                }
            }

            if (sideRailVisible && sideRailHideAtMs > 0 && nowMs >= sideRailHideAtMs && rootContainer != null) {
                hideSideRailLocked(rootContainer.getContext(), true);
            }

            if (pendingReflowW > 0 && pendingReflowH > 0) {
                flushPendingVirtualReflowIfReady();
            }

            if (toastPillView != null
                    && toastPillView.getVisibility() == View.VISIBLE
                    && lastToastHideAtMs > 0
                    && nowMs >= lastToastHideAtMs
                    && !edgeSnapReady
                    && !activelyResizing
                    && !pullExpandReady) {
                lastToastHideAtMs = 0L;
                final TextView pill = toastPillView;
                pill.animate()
                        .alpha(0f)
                        .translationY(-dp(pill.getContext(), 3))
                        .setDuration(160L)
                        .withEndAction(() -> {
                            if (lastToastHideAtMs == 0L) {
                                pill.setVisibility(View.GONE);
                                pill.setAlpha(1f);
                                pill.setTranslationY(0f);
                            }
                        })
                        .start();
            }

            if (nowMs >= lastActionHighlightUntilMs && rootContainer != null
                    && !edgeSnapReady && !activelyResizing && !pullExpandReady) {
                Context ctx = rootContainer.getContext();
                if (cardBorderDrawable != null) {
                    cardBorderDrawable.setStroke(dp(ctx, 1.0f), IDLE_RIM_COLOR);
                }
                if (sidebarBgDrawable != null) {
                    sidebarBgDrawable.setStroke(dp(ctx, 1), 0x6638BDF8);
                }
                if (topMenuDotsIcon != null) {
                    topMenuDotsIcon.setTintColor(sideRailVisible ? 0xFF38BDF8 : 0xEBFFFFFF);
                }
                setDotColor(sidebarDot, 0xFF22C55E);
            }
            MAIN.postDelayed(this, 600L);
        }
    };

    private static void setDotColor(View dot, int color) {
        if (dot != null && dot.getBackground() instanceof GradientDrawable) {
            ((GradientDrawable) dot.getBackground()).setColor(color);
        }
    }

    private static synchronized ExecutorService ensureIoExecutor() {
        if (ioExecutor == null || ioExecutor.isShutdown()) {
            ioExecutor = Executors.newSingleThreadExecutor(r -> {
                Thread t = new Thread(r, "moralink-pip-io");
                t.setDaemon(true);
                return t;
            });
        }
        return ioExecutor;
    }

    private static MenuButton makeMenuActionBtn(
            Context ctx, int iconType, String labelText, int bgColor, int fgColor) {
        LinearLayout box = new LinearLayout(ctx);
        box.setOrientation(LinearLayout.VERTICAL);
        box.setGravity(Gravity.CENTER);
        box.setClickable(true);
        box.setPadding(dp(ctx, 2), dp(ctx, 4), dp(ctx, 2), dp(ctx, 4));
        GradientDrawable bg = new GradientDrawable();
        bg.setCornerRadius(dp(ctx, 11));
        bg.setColor(bgColor);
        box.setBackground(bg);

        PipIconView icon = new PipIconView(ctx, iconType, fgColor);
        icon.setStrokeRatio(2.0f);
        LinearLayout.LayoutParams iconLp = new LinearLayout.LayoutParams(dp(ctx, 16), dp(ctx, 16));
        iconLp.bottomMargin = dp(ctx, 2.5f);
        box.addView(icon, iconLp);

        TextView label = new TextView(ctx);
        label.setText(labelText);
        label.setTextColor(fgColor);
        label.setTextSize(TypedValue.COMPLEX_UNIT_SP, 8.8f);
        label.setTypeface(Typeface.create(Typeface.DEFAULT, Typeface.BOLD));
        label.setGravity(Gravity.CENTER);
        label.setSingleLine(true);
        label.setIncludeFontPadding(false);
        box.addView(label, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT));

        installPressScaleFeedback(box, 0.88f);
        return new MenuButton(box, bg, icon, label);
    }

    private static void installPressScaleFeedback(View target, float pressedScale) {
        target.setOnTouchListener((v, ev) -> {
            switch (ev.getActionMasked()) {
                case MotionEvent.ACTION_DOWN:
                    v.animate().cancel();
                    v.animate().scaleX(pressedScale).scaleY(pressedScale).setDuration(75L).start();
                    try {
                        v.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP);
                    } catch (Throwable ignored) {
                    }
                    break;
                case MotionEvent.ACTION_UP:
                case MotionEvent.ACTION_CANCEL:
                    v.animate().cancel();
                    v.animate().scaleX(1f).scaleY(1f).setDuration(120L).start();
                    break;
                default:
                    break;
            }
            return false;
        });
    }

    private static LinearLayout.LayoutParams makeMenuItemLp(Context ctx, boolean withStartGap) {
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(dp(ctx, 38), dp(ctx, 40));
        if (withStartGap) {
            lp.leftMargin = dp(ctx, 4);
        }
        return lp;
    }

    private static String normalizeSize(String raw) {
        String s = raw == null ? "" : raw.trim().toLowerCase();
        if ("custom".equals(s)) return SIZE_CUSTOM;
        if ("large".equals(s) || "l".equals(s) || "big".equals(s)) return SIZE_LARGE;
        if ("medium".equals(s) || "m".equals(s) || "mid".equals(s)) return SIZE_MEDIUM;
        return SIZE_SMALL;
    }

    private static int[] computeVideoDimsPx(Context ctx, DisplayMetrics dm) {
        int minW = dp(ctx, 108);
        int maxW = Math.max(minW, (int) (dm.widthPixels * 0.92f));
        int minH = dp(ctx, 108);
        int maxFreeH = Math.max(minH, (int) (dm.heightPixels * 0.84f));

        if (SIZE_CUSTOM.equals(currentSize) && customVideoW > 0 && customVideoH > 0) {
            int w = Math.max(minW, Math.min(maxW, customVideoW));
            int h = Math.max(minH, Math.min(maxFreeH, customVideoH));
            return new int[] { w, h };
        }

        float aspect = (vdWidth > 0 && vdHeight > 0)
                ? ((float) vdHeight / (float) vdWidth)
                : (2400f / 1088f);
        int targetDpW;
        float maxScreenFracH;
        if (SIZE_LARGE.equals(currentSize)) {
            targetDpW = 264;
            maxScreenFracH = 0.76f;
        } else if (SIZE_MEDIUM.equals(currentSize)) {
            targetDpW = 196;
            maxScreenFracH = 0.62f;
        } else {
            targetDpW = 142;
            maxScreenFracH = 0.46f;
        }
        int chromeH = dp(ctx, CHROME_HEIGHT_DP);
        int maxPresetW = Math.max(minW, (int) (dm.widthPixels * 0.86f));
        int maxPresetH = Math.max(minH, (int) (dm.heightPixels * maxScreenFracH));

        int videoW = Math.min(dp(ctx, targetDpW), maxPresetW);
        int contentH = Math.round(videoW * aspect);
        int videoH = contentH + chromeH;
        if (videoH > maxPresetH) {
            videoH = maxPresetH;
            contentH = Math.max(dp(ctx, 80), videoH - chromeH);
            videoW = Math.max(minW, Math.round(contentH / aspect));
        }
        return new int[] { videoW, videoH };
    }

    private static int clampExpandedX(Context ctx, DisplayMetrics dm, int x, int viewW) {
        int w = viewW > 0 ? viewW : dp(ctx, 150);
        int margin = dp(ctx, 6);
        int maxX = Math.max(margin, dm.widthPixels - w - margin);
        return Math.max(margin, Math.min(x, maxX));
    }

    private static int clampY(Context ctx, DisplayMetrics dm, int y, int viewH) {
        int h = viewH > 0 ? viewH : dp(ctx, 260);
        int minY = dp(ctx, 32);
        int maxY = Math.max(minY, dm.heightPixels - h - dp(ctx, 24));
        return Math.max(minY, Math.min(y, maxY));
    }

    private static int dp(Context ctx, float value) {
        return Math.max(1, Math.round(
                TypedValue.applyDimension(
                        TypedValue.COMPLEX_UNIT_DIP, value, ctx.getResources().getDisplayMetrics())));
    }

    private static JSONObject errorJson(String msg) {
        JSONObject out = new JSONObject();
        try {
            out.put("ok", false);
            out.put("error", msg);
        } catch (Throwable ignored) {
        }
        return out;
    }

    private static final class CornerResizeHandleView extends View {
        private final boolean isRight;
        private final Paint arcPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint glowPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final RectF arcBounds = new RectF();
        private boolean active = false;

        CornerResizeHandleView(Context ctx, boolean isRight) {
            super(ctx);
            this.isRight = isRight;
            arcPaint.setStyle(Paint.Style.STROKE);
            arcPaint.setStrokeCap(Paint.Cap.ROUND);
            arcPaint.setStrokeWidth(dp(ctx, 1.8f));
            glowPaint.setStyle(Paint.Style.STROKE);
            glowPaint.setStrokeCap(Paint.Cap.ROUND);
            glowPaint.setStrokeWidth(dp(ctx, 4.0f));
        }

        void setActive(boolean active) {
            this.active = active;
            invalidate();
        }

        @Override
        protected void onDraw(Canvas canvas) {
            super.onDraw(canvas);
            float w = getWidth();
            float h = getHeight();
            float inset = dp(getContext(), 4.5f);
            float r = dp(getContext(), 17.5f);
            if (isRight) {
                arcBounds.set(w - inset - r * 2f, h - inset - r * 2f, w - inset, h - inset);
            } else {
                arcBounds.set(inset, h - inset - r * 2f, inset + r * 2f, h - inset);
            }
            float startAngle = isRight ? 12f : 102f;
            float sweepAngle = 66f;
            if (active) {
                glowPaint.setColor(0x6638BDF8);
                canvas.drawArc(arcBounds, startAngle, sweepAngle, false, glowPaint);
            }
            arcPaint.setColor(active ? 0xFF38BDF8 : 0x4AFFFFFF);
            canvas.drawArc(arcBounds, startAngle, sweepAngle, false, arcPaint);
        }
    }
}
