package ai.astmora.moralink;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.ActivityInfo;
import android.graphics.Color;
import android.graphics.Rect;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.media.MediaCodec;
import android.media.MediaFormat;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.Process;
import android.text.InputType;
import android.text.TextUtils;
import android.util.DisplayMetrics;
import android.util.Log;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.View;
import android.view.ViewConfiguration;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputMethodManager;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.HorizontalScrollView;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;
import android.widget.Toast;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.util.ArrayList;
import java.util.List;
import org.json.JSONArray;
import org.json.JSONObject;

public class ViewerActivity extends Activity
        implements SurfaceHolder.Callback, ViewerForegroundService.SessionListener {
    private static final String TAG = "MoraLinkViewer";
    public static final String EXTRA_ADDR = "addr";
    public static final String EXTRA_FPS = "fps";
    public static final String EXTRA_BITRATE = "bitrate";
    public static final String EXTRA_AUDIO = "audio";
    public static final String EXTRA_VMODE = "vmode";
    public static final String EXTRA_AUTO_RES = "auto_res";
    public static final String EXTRA_TARGET_NAME = "target_name";
    public static final String EXTRA_TARGET_PLATFORM = "target_platform";
    public static final String EXTRA_LINK_LABEL = "link_label";
    public static final String EXTRA_FIT_MODE = "fit_mode";
    public static final String PREFS_NAME = "moralink_viewer_prefs";
    public static final String PREF_FIT_MODE = "fit_mode";

    private static final int[] FPS_OPTIONS = {30, 60, 90, 120};
    private static final int[] BITRATE_OPTIONS_MBPS = {4, 8, 14, 24, 40};

    private static final int MAX_AU_BYTES = 4 * 1024 * 1024;
    private static final int MOD_OFF = 0;
    private static final int MOD_ONCE = 1;
    private static final int MOD_LOCKED = 2;

    private final Handler uiHandler = new Handler(Looper.getMainLooper());
    private final Object renderLock = new Object();

    private FrameLayout rootLayout;
    private SurfaceView surfaceView;
    private CursorOverlayView cursorOverlay;
    private ImeBridgeView imeView;

    // Redesigned mobile floating orb + frosted grouped control sheet
    private LinearLayout floatingOrb;
    private View orbDot;
    private TextView orbLabel;
    private FrameLayout sheetBackdrop;
    private LinearLayout controlSheet;
    private TextView sheetTitleView;
    private TextView hudText;
    private TextView layoutSwitchChip;
    private LinearLayout androidControlsGroup;
    private LinearLayout pcControlsGroup;
    private TextView modeDirectSeg;
    private TextView modeTrackpadSeg;
    private TextView modeGameSeg;
    private TextView fitContainSeg;
    private TextView fitCoverSeg;
    private TextView fitStretchSeg;
    private final Button[] fpsButtons = new Button[FPS_OPTIONS.length];
    private final Button[] bitrateButtons = new Button[BITRATE_OPTIONS_MBPS.length];
    private LinearLayout remoteResGroup;
    private Button rightClickBtn;
    private Button keyBarBtn;
    private Button audioBtn;
    private Button fitOrRefreshBtn;
    private Button zoomResetBtn;
    private LinearLayout connectingCard;
    private TextView connectingText;
    private TextView connectingSub;
    private LinearLayout connectingActionRow;

    private HorizontalScrollView keyBarScroll;
    private Button ctrlModBtn;
    private Button altModBtn;
    private Button shiftModBtn;
    private Button winModBtn;

    private volatile boolean uiAlive = false;
    private volatile boolean decodingActive = false;
    private volatile long viewerHandle = 0;
    private volatile boolean firstFrameRendered = false;
    private volatile boolean sessionErrorDisplayed = false;

    private String targetAddr = "";
    private String targetName = "";
    private String targetPlatform = "";
    private String linkLabel = "";
    private boolean remoteAndroidUi = false;
    private boolean userOverrodePlatformUi = false;
    private int reqFps = 60;
    private int reqBitrate = 10_000_000;
    private boolean audioEnabled = true;
    private int virtualDisplayMode = 0;
    private boolean autoResolution = false;
    private int fitMode = ViewportMath.FIT_CONTAIN;

    private int safeTopInset = 0;
    private int safeLeftInset = 0;
    private int safeRightInset = 0;
    private int safeBottomInset = 0;
    private boolean orbInitialized = false;
    private final Runnable orbDimTask = () -> {
        if (this.floatingOrb != null && !this.toolbarExpanded) {
            this.floatingOrb.animate().alpha(0.38f).setDuration(260).start();
        }
    };

    private volatile int videoW = 1920;
    private volatile int videoH = 1080;
    private volatile int videoFps = 60;
    private int surfaceAppliedFps = 0;
    private int rootW = 0;
    private int rootH = 0;
    private boolean autoOrientation = true;
    private boolean landscapeLocked = true;

    private Surface activeSurface = null;
    private MediaCodec decoder = null;
    private int codecConfigGen = -1;
    private int codecW = 0;
    private int codecH = 0;
    private long lastIdrRequestMs = 0;

    private Thread decodeThread;
    private TouchInputController touchController;
    private boolean toolbarExpanded = false;
    private boolean keyBarVisible = false;
    private long lastBackPressMs = 0;
    private android.window.OnBackInvokedCallback backInvokedCallback;

    private int modCtrl = MOD_OFF;
    private int modAlt = MOD_OFF;
    private int modShift = MOD_OFF;
    private int modWin = MOD_OFF;

    private int cursorShape = CursorOverlayView.SHAPE_DEFAULT;
    private long prevStatsFrames = 0;
    private long prevStatsTimeMs = 0;

    private ClipboardManager clipboardManager;
    private ClipboardManager.OnPrimaryClipChangedListener clipListener;
    private volatile String lastClipboardSynced = "";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        applyDisplayCutoutEdgeToEdge();

        initParamsFromIntentOrService(getIntent());
        if (targetAddr.isEmpty()) {
            Log.w(TAG, "ViewerActivity started with empty targetAddr; finishing");
            finish();
            return;
        }
        Log.i(TAG, "ViewerActivity onCreate target=" + targetName + " addr=" + targetAddr
                + " fps=" + reqFps + " bitrate=" + reqBitrate + " vmode=" + virtualDisplayMode
                + " link=" + linkLabel);

        buildUi();
        applyImmersiveMode();
        initTouchController();
        touchController.setFitMode(fitMode);
        refreshStreamParamsUi();
        registerClipboardListener();

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            backInvokedCallback = this::handleBackKey;
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    android.window.OnBackInvokedDispatcher.PRIORITY_DEFAULT, backInvokedCallback);
        }

        uiAlive = true;
        ensureServiceSession();
        ViewerForegroundService.setUiListener(this);
        uiHandler.postDelayed(hudUpdater, 450);
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        String newAddr = intent.getStringExtra(EXTRA_ADDR);
        if (newAddr != null && !newAddr.trim().isEmpty() && !newAddr.trim().equals(targetAddr)) {
            stopDecodeThread();
            firstFrameRendered = false;
            initParamsFromIntentOrService(intent);
            showConnectingLoading();
            if (sheetTitleView != null) {
                sheetTitleView.setText(targetName.isEmpty() ? targetAddr : targetName);
            }
            if (audioBtn != null) {
                audioBtn.setText(audioEnabled ? "声音开" : "已静音");
                styleSheetTile(audioBtn, !audioEnabled);
            }
            refreshControlSheetModeUi();
            ensureServiceSession();
            ViewerForegroundService.setUiListener(this);
        }
    }

    private void initParamsFromIntentOrService(Intent intent) {
        ViewerForegroundService.Snapshot snap = ViewerForegroundService.snapshot();
        String addrExtra = intent != null ? intent.getStringExtra(EXTRA_ADDR) : null;
        if (addrExtra != null && !addrExtra.trim().isEmpty()) {
            targetAddr = addrExtra.trim();
            reqFps = intent.getIntExtra(EXTRA_FPS, 60);
            reqBitrate = intent.getIntExtra(EXTRA_BITRATE, 10_000_000);
            audioEnabled = intent.getBooleanExtra(EXTRA_AUDIO, true);
            virtualDisplayMode = intent.getIntExtra(EXTRA_VMODE, 0);
            autoResolution = intent.getBooleanExtra(EXTRA_AUTO_RES, false);
            String n = intent.getStringExtra(EXTRA_TARGET_NAME);
            targetName = n != null ? n.trim() : "";
            String p = intent.getStringExtra(EXTRA_TARGET_PLATFORM);
            targetPlatform = p != null ? p.trim().toLowerCase() : "";
            String ll = intent.getStringExtra(EXTRA_LINK_LABEL);
            linkLabel = ll != null ? ll.trim() : "";
            remoteAndroidUi = "android".equals(targetPlatform) || "harmonyos".equals(targetPlatform);
            userOverrodePlatformUi = false;
        } else if (snap.active) {
            targetAddr = snap.addr;
            audioEnabled = snap.audioEnabled;
        } else {
            targetAddr = "";
        }
        SharedPreferences prefs = getSharedPreferences(PREFS_NAME, MODE_PRIVATE);
        int savedFit = prefs.getInt(PREF_FIT_MODE, ViewportMath.FIT_CONTAIN);
        int extraFit = intent != null ? intent.getIntExtra(EXTRA_FIT_MODE, -1) : -1;
        int chosenFit = extraFit >= 0 ? extraFit : savedFit;
        fitMode = (chosenFit == ViewportMath.FIT_COVER || chosenFit == ViewportMath.FIT_STRETCH)
                ? chosenFit
                : ViewportMath.FIT_CONTAIN;
    }

    private int[] getPhysicalScreenSize() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            Rect bounds = getWindowManager().getMaximumWindowMetrics().getBounds();
            if (bounds.width() > 0 && bounds.height() > 0) {
                return new int[]{bounds.width(), bounds.height()};
            }
        }
        DisplayMetrics dm = new DisplayMetrics();
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.JELLY_BEAN_MR1) {
            getWindowManager().getDefaultDisplay().getRealMetrics(dm);
        } else {
            dm = getResources().getDisplayMetrics();
        }
        return new int[]{dm.widthPixels, dm.heightPixels};
    }

    private void applyDisplayCutoutEdgeToEdge() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            WindowManager.LayoutParams lp = getWindow().getAttributes();
            if (lp.layoutInDisplayCutoutMode != WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS) {
                lp.layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS;
                getWindow().setAttributes(lp);
            }
            getWindow().setDecorFitsSystemWindows(false);
        } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            WindowManager.LayoutParams lp = getWindow().getAttributes();
            if (lp.layoutInDisplayCutoutMode != WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES) {
                lp.layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
                getWindow().setAttributes(lp);
            }
        }
    }

    private void ensureServiceSession() {
        ViewerForegroundService.Snapshot snap = ViewerForegroundService.snapshot();
        if (snap.active && !snap.inputOnly && snap.addr.equals(targetAddr)) {
            return;
        }
        int reqW = 0;
        int reqH = 0;
        if (autoResolution) {
            int[] screen = getPhysicalScreenSize();
            int longEdge = Math.max(screen[0], screen[1]);
            int shortEdge = Math.min(screen[0], screen[1]);
            int[] auto = ViewportMath.computeAutoResolution(longEdge, shortEdge);
            if (auto != null) {
                reqW = auto[0];
                reqH = auto[1];
            }
        }
        Intent svc = new Intent(this, ViewerForegroundService.class);
        svc.setAction(ViewerForegroundService.ACTION_CONNECT);
        svc.putExtra(ViewerForegroundService.EXTRA_ADDR, targetAddr);
        svc.putExtra(ViewerForegroundService.EXTRA_FPS, reqFps);
        svc.putExtra(ViewerForegroundService.EXTRA_BITRATE, reqBitrate);
        svc.putExtra(ViewerForegroundService.EXTRA_AUDIO, audioEnabled);
        svc.putExtra(ViewerForegroundService.EXTRA_VMODE, virtualDisplayMode);
        svc.putExtra(ViewerForegroundService.EXTRA_REQ_W, reqW);
        svc.putExtra(ViewerForegroundService.EXTRA_REQ_H, reqH);
        svc.putExtra(ViewerForegroundService.EXTRA_INPUT_ONLY, false);
        svc.putExtra(ViewerForegroundService.EXTRA_TARGET_NAME, targetName);
        startForegroundService(svc);
    }

    private void buildUi() {
        rootLayout = new FrameLayout(this);
        rootLayout.setBackgroundColor(0xFF080B12);
        rootLayout.setClipChildren(true);

        surfaceView = new SurfaceView(this);
        surfaceView.getHolder().addCallback(this);
        surfaceView.addOnLayoutChangeListener((v, l, t, r, b, ol, ot, or, ob) -> {
            surfaceView.setPivotX((r - l) * 0.5f);
            surfaceView.setPivotY((b - t) * 0.5f);
        });
        FrameLayout.LayoutParams svLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT, Gravity.CENTER);
        rootLayout.addView(surfaceView, svLp);

        cursorOverlay = new CursorOverlayView(this);
        rootLayout.addView(cursorOverlay, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));

        imeView = new ImeBridgeView(this);
        rootLayout.addView(imeView, new FrameLayout.LayoutParams(1, 1));

        rootLayout.setOnTouchListener((v, ev) -> handleTouch(ev));

        // 1) Centered connecting card (auto-hides on first decoded frame; shows inline error + retry on failure)
        connectingCard = new LinearLayout(this);
        connectingCard.setOrientation(LinearLayout.VERTICAL);
        connectingCard.setGravity(Gravity.CENTER);
        connectingCard.setBackground(roundedDrawable(0xE6111622, 0xFF283548, dp(20)));
        connectingCard.setPadding(dp(24), dp(18), dp(24), dp(18));

        connectingText = new TextView(this);
        connectingText.setTextColor(0xFFF1F5F9);
        connectingText.setTextSize(TypedValue.COMPLEX_UNIT_SP, 15);
        connectingText.setTypeface(null, Typeface.BOLD);
        connectingText.setGravity(Gravity.CENTER);
        connectingText.setText("正在连接 " + (targetName.isEmpty() ? "远端设备" : targetName) + "…");
        connectingCard.addView(connectingText);

        connectingSub = new TextView(this);
        connectingSub.setTextColor(0xFF94A3B8);
        connectingSub.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        connectingSub.setGravity(Gravity.CENTER);
        connectingSub.setPadding(0, dp(4), 0, 0);
        connectingSub.setText(defaultConnectingSubtitle());
        connectingCard.addView(connectingSub);

        connectingActionRow = new LinearLayout(this);
        connectingActionRow.setOrientation(LinearLayout.HORIZONTAL);
        connectingActionRow.setGravity(Gravity.CENTER);
        connectingActionRow.setVisibility(View.GONE);
        LinearLayout.LayoutParams actRowLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        actRowLp.topMargin = dp(14);

        Button retryBtn = makeSheetPillButton("重试连接", false);
        retryBtn.setOnClickListener(v -> retryConnection());
        connectingActionRow.addView(retryBtn, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, dp(36)));

        Button closeBtn = makeSheetPillButton("返回", true);
        closeBtn.setOnClickListener(v -> disconnectAndExit());
        LinearLayout.LayoutParams closeLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, dp(36));
        closeLp.leftMargin = dp(10);
        connectingActionRow.addView(closeBtn, closeLp);

        connectingCard.addView(connectingActionRow, actRowLp);

        FrameLayout.LayoutParams connLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.WRAP_CONTENT, Gravity.CENTER);
        connLp.leftMargin = dp(24);
        connLp.rightMargin = dp(24);
        rootLayout.addView(connectingCard, connLp);

        // 2) Floating 1:1 zoom reset chip (only visible when zoomed in)
        zoomResetBtn = makeCompactChip("1:1 复原", 0xDE111622, 0xFF3B82F6);
        zoomResetBtn.setVisibility(View.GONE);
        zoomResetBtn.setOnClickListener(v -> touchController.resetZoom());
        FrameLayout.LayoutParams zoomLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM | Gravity.CENTER_HORIZONTAL);
        zoomLp.bottomMargin = dp(20);
        rootLayout.addView(zoomResetBtn, zoomLp);

        // 3) Floating PC modifier & shortcut dock (hidden by default)
        keyBarScroll = buildKeyBar();
        FrameLayout.LayoutParams keyBarLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM | Gravity.CENTER_HORIZONTAL);
        keyBarLp.bottomMargin = dp(14);
        keyBarLp.leftMargin = dp(10);
        keyBarLp.rightMargin = dp(10);
        rootLayout.addView(keyBarScroll, keyBarLp);

        // 4) Draggable, edge-docking, auto-dimming floating orb
        floatingOrb = new LinearLayout(this);
        floatingOrb.setOrientation(LinearLayout.HORIZONTAL);
        floatingOrb.setGravity(Gravity.CENTER_VERTICAL);
        floatingOrb.setBackground(roundedDrawable(0xD9111622, 0x6694A3B8, dp(20)));
        floatingOrb.setPadding(dp(11), dp(8), dp(12), dp(8));
        floatingOrb.setElevation(dp(8));

        orbDot = new View(this);
        orbDot.setBackground(circleDrawable(0xFF10B981));
        LinearLayout.LayoutParams dotLp = new LinearLayout.LayoutParams(dp(8), dp(8));
        dotLp.rightMargin = dp(6);
        floatingOrb.addView(orbDot, dotLp);

        orbLabel = new TextView(this);
        orbLabel.setTextColor(0xFFF8FAFC);
        orbLabel.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        orbLabel.setTypeface(Typeface.MONOSPACE, Typeface.BOLD);
        orbLabel.setText("控台");
        floatingOrb.addView(orbLabel);

        FrameLayout.LayoutParams orbLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT, FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP | Gravity.START);
        rootLayout.addView(floatingOrb, orbLp);
        attachOrbDragBehavior();

        // 5) Dimmed backdrop + frosted grouped control sheet
        sheetBackdrop = new FrameLayout(this);
        sheetBackdrop.setBackgroundColor(0x7A000000);
        sheetBackdrop.setVisibility(View.GONE);
        sheetBackdrop.setOnClickListener(v -> setToolbarExpanded(false));

        ScrollView sheetScroll = new ScrollView(this);
        sheetScroll.setVerticalScrollBarEnabled(false);

        controlSheet = buildControlSheet();
        sheetScroll.addView(controlSheet, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT));

        FrameLayout.LayoutParams sheetLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.BOTTOM | Gravity.CENTER_HORIZONTAL);
        sheetLp.leftMargin = dp(12);
        sheetLp.rightMargin = dp(12);
        sheetLp.bottomMargin = dp(14);
        sheetLp.topMargin = dp(24);
        sheetBackdrop.addView(sheetScroll, sheetLp);

        rootLayout.addView(sheetBackdrop, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            rootLayout.setOnApplyWindowInsetsListener((v, insets) -> {
                android.graphics.Insets cutout = insets.getInsets(WindowInsets.Type.displayCutout());
                safeTopInset = Math.max(dp(12), cutout.top + dp(6));
                safeLeftInset = Math.max(dp(10), cutout.left + dp(6));
                safeRightInset = Math.max(dp(10), cutout.right + dp(6));
                safeBottomInset = Math.max(dp(14), cutout.bottom + dp(6));
                dockOrbToEdge(false);
                return insets;
            });
        } else {
            safeTopInset = dp(14);
            safeLeftInset = dp(10);
            safeRightInset = dp(10);
            safeBottomInset = dp(14);
        }

        rootLayout.addOnLayoutChangeListener((v, l, t, r, b, ol, ot, or, ob) -> {
            int nw = r - l;
            int nh = b - t;
            if (nw != rootW || nh != rootH) {
                rootW = nw;
                rootH = nh;
                updateSurfaceLayout();
                if (touchController != null) {
                    touchController.reclampZoom(rootW, rootH, videoW, videoH);
                }
                int maxSheetW = Math.min(nw - dp(24), dp(410));
                if (maxSheetW > dp(240) && sheetScroll.getLayoutParams() instanceof FrameLayout.LayoutParams) {
                    FrameLayout.LayoutParams slp = (FrameLayout.LayoutParams) sheetScroll.getLayoutParams();
                    if (slp.width != maxSheetW) {
                        slp.width = maxSheetW;
                        sheetScroll.setLayoutParams(slp);
                    }
                }
                if (!orbInitialized && nw > 0 && nh > 0) {
                    orbInitialized = true;
                    floatingOrb.post(() -> {
                        floatingOrb.setTranslationX(Math.max(safeLeftInset, nw - floatingOrb.getWidth() - safeRightInset));
                        floatingOrb.setTranslationY(Math.max(safeTopInset, (int) (nh * 0.16f)));
                        scheduleOrbDim();
                    });
                } else {
                    floatingOrb.post(() -> dockOrbToEdge(false));
                }
            }
        });

        setContentView(rootLayout);
        refreshControlSheetModeUi();
    }

    private LinearLayout buildControlSheet() {
        LinearLayout sheet = new LinearLayout(this);
        sheet.setOrientation(LinearLayout.VERTICAL);
        sheet.setBackground(roundedDrawable(0xF5111622, 0xFF283548, dp(24)));
        sheet.setPadding(dp(16), dp(10), dp(16), dp(16));
        sheet.setClickable(true);

        // Drag handle
        View handle = new View(this);
        handle.setBackground(roundedDrawable(0x5594A3B8, 0x00000000, dp(2)));
        LinearLayout.LayoutParams handleLp = new LinearLayout.LayoutParams(dp(38), dp(4));
        handleLp.gravity = Gravity.CENTER_HORIZONTAL;
        handleLp.bottomMargin = dp(12);
        sheet.addView(handle, handleLp);

        // Header: Device Title + Telemetry + Disconnect
        LinearLayout header = new LinearLayout(this);
        header.setOrientation(LinearLayout.HORIZONTAL);
        header.setGravity(Gravity.CENTER_VERTICAL);

        LinearLayout titleCol = new LinearLayout(this);
        titleCol.setOrientation(LinearLayout.VERTICAL);
        sheetTitleView = new TextView(this);
        sheetTitleView.setTextColor(0xFFF8FAFC);
        sheetTitleView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 16);
        sheetTitleView.setTypeface(null, Typeface.BOLD);
        sheetTitleView.setSingleLine(true);
        sheetTitleView.setEllipsize(TextUtils.TruncateAt.END);
        sheetTitleView.setText(targetName.isEmpty() ? "远端控机" : targetName);
        titleCol.addView(sheetTitleView);

        hudText = new TextView(this);
        hudText.setTextColor(0xFF94A3B8);
        hudText.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f);
        hudText.setSingleLine(true);
        hudText.setEllipsize(TextUtils.TruncateAt.END);
        hudText.setPadding(0, dp(2), 0, 0);
        hudText.setText(linkLabel.isEmpty() ? "正在连接…" : (linkLabel + " · 连接中…"));
        titleCol.addView(hudText);

        header.addView(titleCol, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f));

        layoutSwitchChip = new TextView(this);
        layoutSwitchChip.setTextColor(0xFF93C5FD);
        layoutSwitchChip.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11);
        layoutSwitchChip.setBackground(roundedDrawable(0x243B82F6, 0x553B82F6, dp(12)));
        layoutSwitchChip.setPadding(dp(9), dp(5), dp(9), dp(5));
        layoutSwitchChip.setOnClickListener(v -> {
            userOverrodePlatformUi = true;
            remoteAndroidUi = !remoteAndroidUi;
            refreshControlSheetModeUi();
        });
        LinearLayout.LayoutParams chipLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        chipLp.leftMargin = dp(8);
        header.addView(layoutSwitchChip, chipLp);

        Button disconnectBtn = makeSheetPillButton("断开", true);
        disconnectBtn.setOnClickListener(v -> disconnectAndExit());
        LinearLayout.LayoutParams discLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, dp(34));
        discLp.leftMargin = dp(8);
        header.addView(disconnectBtn, discLp);

        sheet.addView(header);

        // Divider
        View div1 = new View(this);
        div1.setBackgroundColor(0x2294A3B8);
        LinearLayout.LayoutParams divLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, dp(1));
        divLp.topMargin = dp(12);
        divLp.bottomMargin = dp(12);
        sheet.addView(div1, divLp);

        // ── Android Target Controls Group ──
        androidControlsGroup = new LinearLayout(this);
        androidControlsGroup.setOrientation(LinearLayout.VERTICAL);

        LinearLayout navRow = new LinearLayout(this);
        navRow.setOrientation(LinearLayout.HORIZONTAL);
        addTileToRow(navRow, "返回", false, () -> {
            sendRemoteKeyTap(0x0001);
            setToolbarExpanded(false);
        });
        addTileToRow(navRow, "主页", false, () -> {
            sendRemoteKeyTap(0xe05b);
            setToolbarExpanded(false);
        });
        addTileToRow(navRow, "多任务", false, () -> {
            sendRemoteKeyTap(0x003d);
            setToolbarExpanded(false);
        });
        addTileToRow(navRow, "通知栏", false, () -> {
            sendRemoteKeyTap(0x003e);
            setToolbarExpanded(false);
        });
        androidControlsGroup.addView(navRow);

        LinearLayout phoneUtilRow = new LinearLayout(this);
        phoneUtilRow.setOrientation(LinearLayout.HORIZONTAL);
        LinearLayout.LayoutParams row2Lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        row2Lp.topMargin = dp(8);
        addTileToRow(phoneUtilRow, "息屏控机", false, () -> {
            sendRemoteKeyTap(0x0043);
            Toast.makeText(this, "已切换远端手机物理屏幕背光", Toast.LENGTH_SHORT).show();
        });
        addTileToRow(phoneUtilRow, "音量 -", false, () -> sendRemoteKeyTap(0x0041));
        addTileToRow(phoneUtilRow, "音量 +", false, () -> sendRemoteKeyTap(0x0042));
        addTileToRow(phoneUtilRow, "软键盘", false, () -> {
            setToolbarExpanded(false);
            showSoftKeyboard();
        });
        androidControlsGroup.addView(phoneUtilRow, row2Lp);
        sheet.addView(androidControlsGroup);

        // ── PC Desktop Target Controls Group ──
        pcControlsGroup = new LinearLayout(this);
        pcControlsGroup.setOrientation(LinearLayout.VERTICAL);

        // 3-way segmented touch mode bar
        LinearLayout segTrack = new LinearLayout(this);
        segTrack.setOrientation(LinearLayout.HORIZONTAL);
        segTrack.setBackground(roundedDrawable(0xFF0A0E17, 0xFF1F2A3E, dp(14)));
        segTrack.setPadding(dp(3), dp(3), dp(3), dp(3));

        modeDirectSeg = makeSegmentItem("直触");
        modeTrackpadSeg = makeSegmentItem("触控板");
        modeGameSeg = makeSegmentItem("游戏视角");
        modeDirectSeg.setOnClickListener(v -> selectTouchMode(TouchInputController.MODE_DIRECT));
        modeTrackpadSeg.setOnClickListener(v -> selectTouchMode(TouchInputController.MODE_TRACKPAD));
        modeGameSeg.setOnClickListener(v -> selectTouchMode(TouchInputController.MODE_GAME_RELATIVE));
        segTrack.addView(modeDirectSeg, new LinearLayout.LayoutParams(0, dp(36), 1f));
        segTrack.addView(modeTrackpadSeg, new LinearLayout.LayoutParams(0, dp(36), 1f));
        segTrack.addView(modeGameSeg, new LinearLayout.LayoutParams(0, dp(36), 1f));
        pcControlsGroup.addView(segTrack);

        LinearLayout pcRow = new LinearLayout(this);
        pcRow.setOrientation(LinearLayout.HORIZONTAL);
        LinearLayout.LayoutParams pcRowLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        pcRowLp.topMargin = dp(8);

        rightClickBtn = addTileToRow(pcRow, "单次右键", false, () -> {
            boolean next = !touchController.isOneShotRightClick();
            touchController.setOneShotRightClick(next);
            styleSheetTile(rightClickBtn, next);
            if (next) {
                setToolbarExpanded(false);
                Toast.makeText(this, "下一次点击将作为鼠标右键", Toast.LENGTH_SHORT).show();
            }
        });
        addTileToRow(pcRow, "软键盘", false, () -> {
            setToolbarExpanded(false);
            showSoftKeyboard();
        });
        keyBarBtn = addTileToRow(pcRow, "组合键栏", false, () -> {
            toggleKeyBar();
            setToolbarExpanded(false);
        });
        addTileToRow(pcRow, "切显示器", false, () -> {
            setToolbarExpanded(false);
            openDisplayPicker();
        });
        pcControlsGroup.addView(pcRow, pcRowLp);
        sheet.addView(pcControlsGroup);

        // ── Universal Row: Clipboard / Audio / Rotate / Fit or Refresh ──
        LinearLayout utilRow = new LinearLayout(this);
        utilRow.setOrientation(LinearLayout.HORIZONTAL);
        LinearLayout.LayoutParams utilLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        utilLp.topMargin = dp(8);

        addTileToRow(utilRow, "发剪贴板", false, () -> {
            pushLocalClipboardNow(true);
            setToolbarExpanded(false);
        });
        audioBtn = addTileToRow(utilRow, audioEnabled ? "声音开" : "已静音", !audioEnabled, this::toggleAudio);
        addTileToRow(utilRow, "旋转画面", false, () -> {
            toggleOrientationManual();
            setToolbarExpanded(false);
        });
        fitOrRefreshBtn = addTileToRow(utilRow, "适配画幅", false, () -> {
            if (remoteAndroidUi) {
                long h = viewerHandle;
                if (h != 0) NativeBridge.viewerRequestIdr(h);
                if (touchController != null) touchController.resetZoom();
                Toast.makeText(this, "已刷新关键帧并重置缩放", Toast.LENGTH_SHORT).show();
            } else {
                requestFitResolution();
            }
            setToolbarExpanded(false);
        });
        sheet.addView(utilRow, utilLp);

        // ── Divider 2: Live Stream Params & Black-Bar Elimination ──
        View div2 = new View(this);
        div2.setBackgroundColor(0x2294A3B8);
        LinearLayout.LayoutParams div2Lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, dp(1));
        div2Lp.topMargin = dp(12);
        div2Lp.bottomMargin = dp(10);
        sheet.addView(div2, div2Lp);

        // 1) Display Fit Mode (Black-bar optimization)
        sheet.addView(makeSectionCaption("画面填充（消除黑边）"));
        LinearLayout fitTrack = new LinearLayout(this);
        fitTrack.setOrientation(LinearLayout.HORIZONTAL);
        fitTrack.setBackground(roundedDrawable(0xFF0A0E17, 0xFF1F2A3E, dp(14)));
        fitTrack.setPadding(dp(3), dp(3), dp(3), dp(3));

        fitContainSeg = makeSegmentItem("完整适应");
        fitCoverSeg = makeSegmentItem("裁边满屏");
        fitStretchSeg = makeSegmentItem("拉伸铺满");
        fitContainSeg.setOnClickListener(v -> selectFitMode(ViewportMath.FIT_CONTAIN));
        fitCoverSeg.setOnClickListener(v -> selectFitMode(ViewportMath.FIT_COVER));
        fitStretchSeg.setOnClickListener(v -> selectFitMode(ViewportMath.FIT_STRETCH));
        fitTrack.addView(fitContainSeg, new LinearLayout.LayoutParams(0, dp(34), 1f));
        fitTrack.addView(fitCoverSeg, new LinearLayout.LayoutParams(0, dp(34), 1f));
        fitTrack.addView(fitStretchSeg, new LinearLayout.LayoutParams(0, dp(34), 1f));
        sheet.addView(fitTrack);

        // 2) Live Remote FPS
        sheet.addView(makeSectionCaption("远端帧率（实时生效）"));
        LinearLayout fpsRow = new LinearLayout(this);
        fpsRow.setOrientation(LinearLayout.HORIZONTAL);
        for (int i = 0; i < FPS_OPTIONS.length; i++) {
            final int fpsOpt = FPS_OPTIONS[i];
            fpsButtons[i] = addCompactOptionTile(fpsRow, fpsOpt + " FPS", reqFps == fpsOpt,
                    () -> applyLiveStreamParams(fpsOpt, 0));
        }
        sheet.addView(fpsRow);

        // 3) Live Remote Bitrate Ceiling
        sheet.addView(makeSectionCaption("远端码率上限（实时生效）"));
        LinearLayout brRow = new LinearLayout(this);
        brRow.setOrientation(LinearLayout.HORIZONTAL);
        int curMbps = Math.max(1, (reqBitrate + 500_000) / 1_000_000);
        for (int i = 0; i < BITRATE_OPTIONS_MBPS.length; i++) {
            final int mbpsOpt = BITRATE_OPTIONS_MBPS[i];
            bitrateButtons[i] = addCompactOptionTile(brRow, mbpsOpt + "M", curMbps == mbpsOpt,
                    () -> applyLiveStreamParams(0, mbpsOpt * 1_000_000));
        }
        sheet.addView(brRow);

        // 4) Remote Resolution Presets (PC targets)
        remoteResGroup = new LinearLayout(this);
        remoteResGroup.setOrientation(LinearLayout.VERTICAL);
        remoteResGroup.addView(makeSectionCaption("远端分辨率（适配屏幕比例去黑边）"));
        LinearLayout resRow = new LinearLayout(this);
        resRow.setOrientation(LinearLayout.HORIZONTAL);
        addCompactOptionTile(resRow, "匹配本机", false, () -> {
            requestFitResolution();
            setToolbarExpanded(false);
        });
        addCompactOptionTile(resRow, "720P", false, () -> {
            requestPresetResolution(1280, 720);
            setToolbarExpanded(false);
        });
        addCompactOptionTile(resRow, "1080P", false, () -> {
            requestPresetResolution(1920, 1080);
            setToolbarExpanded(false);
        });
        addCompactOptionTile(resRow, "1440P", false, () -> {
            requestPresetResolution(2560, 1440);
            setToolbarExpanded(false);
        });
        remoteResGroup.addView(resRow);
        sheet.addView(remoteResGroup);

        return sheet;
    }

    private TextView makeSectionCaption(String text) {
        TextView tv = new TextView(this);
        tv.setText(text);
        tv.setTextColor(0xFF94A3B8);
        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11);
        tv.setPadding(dp(2), dp(8), dp(2), dp(5));
        return tv;
    }

    private Button addCompactOptionTile(LinearLayout row, String label, boolean active, Runnable onClick) {
        Button b = new Button(this);
        b.setAllCaps(false);
        b.setText(label);
        b.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f);
        b.setTypeface(null, Typeface.BOLD);
        b.setTextColor(0xFFF1F5F9);
        b.setMinWidth(0);
        b.setMinimumWidth(0);
        b.setMinHeight(0);
        b.setMinimumHeight(0);
        b.setPadding(dp(2), dp(6), dp(2), dp(6));
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(0, dp(36), 1f);
        if (row.getChildCount() > 0) {
            lp.leftMargin = dp(6);
        }
        b.setLayoutParams(lp);
        styleSheetTile(b, active);
        b.setOnClickListener(v -> onClick.run());
        row.addView(b);
        return b;
    }

    private void selectFitMode(int mode) {
        int clamped = (mode == ViewportMath.FIT_COVER || mode == ViewportMath.FIT_STRETCH)
                ? mode
                : ViewportMath.FIT_CONTAIN;
        fitMode = clamped;
        getSharedPreferences(PREFS_NAME, MODE_PRIVATE)
                .edit()
                .putInt(PREF_FIT_MODE, clamped)
                .apply();
        if (touchController != null) {
            touchController.setFitMode(clamped);
            touchController.resetZoom();
        }
        updateSurfaceLayout();
        refreshStreamParamsUi();
        String msg = clamped == ViewportMath.FIT_COVER
                ? "裁边满屏：已消除黑边，双指可拖动边缘画面"
                : (clamped == ViewportMath.FIT_STRETCH
                        ? "拉伸铺满：无黑边、无裁剪"
                        : "完整适应：保持原始画面比例");
        Toast.makeText(this, msg, Toast.LENGTH_SHORT).show();
    }

    private void applyLiveStreamParams(int newFps, int newBitrateBps) {
        if (newFps > 0) {
            reqFps = newFps;
            videoFps = newFps;
            synchronized (renderLock) {
                applySurfaceFrameRateLocked(activeSurface, newFps);
            }
        }
        if (newBitrateBps > 0) {
            reqBitrate = newBitrateBps;
        }
        refreshStreamParamsUi();
        long h = viewerHandle;
        if (h == 0) {
            Toast.makeText(this, "参数已保存，连接建立后生效", Toast.LENGTH_SHORT).show();
            return;
        }
        boolean ok = NativeBridge.viewerSetStreamParams(h, newFps, newBitrateBps, -1);
        if (ok) {
            String msg = newFps > 0
                    ? ("已实时调整远端帧率 → " + newFps + " FPS")
                    : ("已实时调整远端码率上限 → " + Math.max(1, (newBitrateBps + 500_000) / 1_000_000) + " Mbps");
            Toast.makeText(this, msg, Toast.LENGTH_SHORT).show();
        } else {
            Toast.makeText(this, "实时参数下发失败，请检查连接状态", Toast.LENGTH_SHORT).show();
        }
    }

    private void requestPresetResolution(int w, int h) {
        long handle = viewerHandle;
        if (handle == 0) {
            return;
        }
        int scalePct = Math.max(100, Math.min(250, Math.round(getResources().getDisplayMetrics().density * 100f)));
        NativeBridge.viewerRequestResolution(handle, w, h, scalePct);
        Toast.makeText(this, "已请求远端切换至 " + w + "×" + h, Toast.LENGTH_SHORT).show();
    }

    private void refreshStreamParamsUi() {
        styleSegmentItem(fitContainSeg, fitMode == ViewportMath.FIT_CONTAIN);
        styleSegmentItem(fitCoverSeg, fitMode == ViewportMath.FIT_COVER);
        styleSegmentItem(fitStretchSeg, fitMode == ViewportMath.FIT_STRETCH);
        for (int i = 0; i < FPS_OPTIONS.length; i++) {
            if (fpsButtons[i] != null) {
                styleSheetTile(fpsButtons[i], reqFps == FPS_OPTIONS[i]);
            }
        }
        int curMbps = Math.max(1, (reqBitrate + 500_000) / 1_000_000);
        int nearestIdx = 0;
        int bestDiff = Integer.MAX_VALUE;
        for (int i = 0; i < BITRATE_OPTIONS_MBPS.length; i++) {
            int diff = Math.abs(BITRATE_OPTIONS_MBPS[i] - curMbps);
            if (diff < bestDiff) {
                bestDiff = diff;
                nearestIdx = i;
            }
        }
        for (int i = 0; i < BITRATE_OPTIONS_MBPS.length; i++) {
            if (bitrateButtons[i] != null) {
                styleSheetTile(bitrateButtons[i], i == nearestIdx && bestDiff <= 2);
            }
        }
        if (remoteResGroup != null) {
            remoteResGroup.setVisibility(remoteAndroidUi ? View.GONE : View.VISIBLE);
        }
    }

    private void attachOrbDragBehavior() {
        final int slop = ViewConfiguration.get(this).getScaledTouchSlop();
        final float[] downRaw = new float[2];
        final float[] startTx = new float[2];
        final boolean[] dragging = new boolean[1];

        floatingOrb.setOnTouchListener((v, ev) -> {
            switch (ev.getActionMasked()) {
                case MotionEvent.ACTION_DOWN:
                    uiHandler.removeCallbacks(orbDimTask);
                    floatingOrb.animate().cancel();
                    floatingOrb.setAlpha(1f);
                    downRaw[0] = ev.getRawX();
                    downRaw[1] = ev.getRawY();
                    startTx[0] = floatingOrb.getTranslationX();
                    startTx[1] = floatingOrb.getTranslationY();
                    dragging[0] = false;
                    return true;
                case MotionEvent.ACTION_MOVE:
                    float dx = ev.getRawX() - downRaw[0];
                    float dy = ev.getRawY() - downRaw[1];
                    if (!dragging[0] && (Math.abs(dx) > slop || Math.abs(dy) > slop)) {
                        dragging[0] = true;
                    }
                    if (dragging[0]) {
                        float maxX = Math.max(safeLeftInset, rootW - floatingOrb.getWidth() - safeRightInset);
                        float maxY = Math.max(safeTopInset, rootH - floatingOrb.getHeight() - safeBottomInset);
                        floatingOrb.setTranslationX(Math.max(safeLeftInset, Math.min(maxX, startTx[0] + dx)));
                        floatingOrb.setTranslationY(Math.max(safeTopInset, Math.min(maxY, startTx[1] + dy)));
                    }
                    return true;
                case MotionEvent.ACTION_UP:
                case MotionEvent.ACTION_CANCEL:
                    if (dragging[0]) {
                        dockOrbToEdge(true);
                        scheduleOrbDim();
                    } else if (ev.getActionMasked() == MotionEvent.ACTION_UP) {
                        setToolbarExpanded(!toolbarExpanded);
                    }
                    return true;
                default:
                    return false;
            }
        });
    }

    private void dockOrbToEdge(boolean animate) {
        if (floatingOrb == null || rootW <= 0 || rootH <= 0) {
            return;
        }
        int orbW = floatingOrb.getWidth();
        int orbH = floatingOrb.getHeight();
        if (orbW <= 0 || orbH <= 0) {
            return;
        }
        float centerX = floatingOrb.getTranslationX() + orbW * 0.5f;
        float targetX = centerX < rootW * 0.5f
                ? safeLeftInset
                : Math.max(safeLeftInset, rootW - orbW - safeRightInset);
        float maxY = Math.max(safeTopInset, rootH - orbH - safeBottomInset);
        float targetY = Math.max(safeTopInset, Math.min(maxY, floatingOrb.getTranslationY()));
        if (animate) {
            floatingOrb.animate().translationX(targetX).translationY(targetY).setDuration(180).start();
        } else {
            floatingOrb.setTranslationX(targetX);
            floatingOrb.setTranslationY(targetY);
        }
    }

    private void scheduleOrbDim() {
        uiHandler.removeCallbacks(orbDimTask);
        if (!toolbarExpanded) {
            uiHandler.postDelayed(orbDimTask, 3200L);
        }
    }

    private void refreshControlSheetModeUi() {
        if (androidControlsGroup != null) {
            androidControlsGroup.setVisibility(remoteAndroidUi ? View.VISIBLE : View.GONE);
        }
        if (pcControlsGroup != null) {
            pcControlsGroup.setVisibility(remoteAndroidUi ? View.GONE : View.VISIBLE);
        }
        if (layoutSwitchChip != null) {
            layoutSwitchChip.setText(remoteAndroidUi ? "手机键位 ⇄" : "电脑键位 ⇄");
        }
        if (fitOrRefreshBtn != null) {
            fitOrRefreshBtn.setText(remoteAndroidUi ? "刷新画面" : "适配画幅");
        }
        updateTouchModeSegments();
        refreshStreamParamsUi();
    }

    private void updateTouchModeSegments() {
        int cur = touchController != null ? touchController.getMode() : TouchInputController.MODE_DIRECT;
        styleSegmentItem(modeDirectSeg, cur == TouchInputController.MODE_DIRECT);
        styleSegmentItem(modeTrackpadSeg, cur == TouchInputController.MODE_TRACKPAD);
        styleSegmentItem(modeGameSeg, cur == TouchInputController.MODE_GAME_RELATIVE);
    }

    private void selectTouchMode(int mode) {
        if (touchController == null) return;
        touchController.setMode(mode);
        if (mode != TouchInputController.MODE_DIRECT) {
            touchController.resetZoom();
        }
        updateTouchModeSegments();
        syncCursorOverlay();
        setToolbarExpanded(false);
        Toast.makeText(this,
                mode == TouchInputController.MODE_DIRECT
                        ? "直触模式：单指点击/拖拽，双指捏合缩放"
                        : (mode == TouchInputController.MODE_TRACKPAD
                                ? "触控板模式：单指移光标，双指轻触右键，双指滑动滚轮"
                                : "游戏视角模式：滑动转视角，单指左键，双指右键"),
                Toast.LENGTH_SHORT).show();
    }

    private HorizontalScrollView buildKeyBar() {
        HorizontalScrollView scroll = new HorizontalScrollView(this);
        scroll.setHorizontalScrollBarEnabled(false);
        scroll.setVisibility(View.GONE);

        LinearLayout bar = new LinearLayout(this);
        bar.setOrientation(LinearLayout.HORIZONTAL);
        bar.setGravity(Gravity.CENTER_VERTICAL);
        bar.setBackground(pillDrawable(0xD80F172A, 0xFF334155));
        bar.setPadding(dp(8), dp(5), dp(8), dp(5));

        ctrlModBtn = makeKeyBarButton("Ctrl");
        ctrlModBtn.setOnClickListener(v -> {
            modCtrl = cycleModifier(0x001d, modCtrl, ctrlModBtn);
        });
        bar.addView(ctrlModBtn);

        altModBtn = makeKeyBarButton("Alt");
        altModBtn.setOnClickListener(v -> {
            modAlt = cycleModifier(0x0038, modAlt, altModBtn);
        });
        bar.addView(altModBtn);

        shiftModBtn = makeKeyBarButton("Shift");
        shiftModBtn.setOnClickListener(v -> {
            modShift = cycleModifier(0x002a, modShift, shiftModBtn);
        });
        bar.addView(shiftModBtn);

        winModBtn = makeKeyBarButton("Win");
        winModBtn.setOnClickListener(v -> {
            modWin = cycleModifier(0xe05b, modWin, winModBtn);
        });
        bar.addView(winModBtn);

        addTapKeyButton(bar, "Esc", 0x0001);
        addTapKeyButton(bar, "Tab", 0x000f);
        addTapKeyButton(bar, "Del", 0xe053);
        addTapKeyButton(bar, "←", 0xe04b);
        addTapKeyButton(bar, "↑", 0xe048);
        addTapKeyButton(bar, "↓", 0xe050);
        addTapKeyButton(bar, "→", 0xe04d);
        addComboButton(bar, "Ctrl+C", 0x001d, 0x002e);
        addComboButton(bar, "Ctrl+V", 0x001d, 0x002f);
        addComboButton(bar, "Alt+Tab", 0x0038, 0x000f);
        addComboButton(bar, "Win+D", 0xe05b, 0x0020);
        addTapKeyButton(bar, "F11", 0x0057);

        scroll.addView(bar);
        return scroll;
    }

    private Button makeKeyBarButton(String label) {
        Button b = new Button(this);
        b.setAllCaps(false);
        b.setText(label);
        b.setTextColor(Color.WHITE);
        b.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        b.setMinWidth(0);
        b.setMinimumWidth(0);
        b.setMinHeight(0);
        b.setMinimumHeight(0);
        b.setPadding(dp(10), dp(6), dp(10), dp(6));
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        lp.rightMargin = dp(6);
        b.setLayoutParams(lp);
        b.setBackground(pillDrawable(0xFF1E293B, 0xFF475569));
        return b;
    }

    private void addTapKeyButton(LinearLayout bar, String label, int scanCode) {
        Button b = makeKeyBarButton(label);
        b.setOnClickListener(v -> sendRemoteKeyTap(scanCode));
        bar.addView(b);
    }

    private void addComboButton(LinearLayout bar, String label, int modScan, int keyScan) {
        Button b = makeKeyBarButton(label);
        b.setOnClickListener(v -> {
            long h = viewerHandle;
            if (h == 0) return;
            NativeBridge.viewerSendKey(h, modScan, true);
            NativeBridge.viewerSendKey(h, keyScan, true);
            NativeBridge.viewerSendKey(h, keyScan, false);
            NativeBridge.viewerSendKey(h, modScan, false);
            releaseOnceModifiers();
        });
        bar.addView(b);
    }

    private int cycleModifier(int scanCode, int state, Button btn) {
        long h = viewerHandle;
        int next = (state + 1) % 3;
        if (next == MOD_ONCE) {
            if (h != 0) NativeBridge.viewerSendKey(h, scanCode, true);
            btn.setBackground(pillDrawable(0xFF0284C7, 0xFF38BDF8));
        } else if (next == MOD_LOCKED) {
            btn.setBackground(pillDrawable(0xFF059669, 0xFF10B981));
        } else {
            if (h != 0) NativeBridge.viewerSendKey(h, scanCode, false);
            btn.setBackground(pillDrawable(0xFF1E293B, 0xFF475569));
        }
        return next;
    }

    private void releaseOnceModifiers() {
        long h = viewerHandle;
        if (modCtrl == MOD_ONCE) {
            modCtrl = MOD_OFF;
            if (h != 0) NativeBridge.viewerSendKey(h, 0x001d, false);
            ctrlModBtn.setBackground(pillDrawable(0xFF1E293B, 0xFF475569));
        }
        if (modAlt == MOD_ONCE) {
            modAlt = MOD_OFF;
            if (h != 0) NativeBridge.viewerSendKey(h, 0x0038, false);
            altModBtn.setBackground(pillDrawable(0xFF1E293B, 0xFF475569));
        }
        if (modShift == MOD_ONCE) {
            modShift = MOD_OFF;
            if (h != 0) NativeBridge.viewerSendKey(h, 0x002a, false);
            shiftModBtn.setBackground(pillDrawable(0xFF1E293B, 0xFF475569));
        }
        if (modWin == MOD_ONCE) {
            modWin = MOD_OFF;
            if (h != 0) NativeBridge.viewerSendKey(h, 0xe05b, false);
            winModBtn.setBackground(pillDrawable(0xFF1E293B, 0xFF475569));
        }
    }

    private void resetAllModifiersUi() {
        modCtrl = MOD_OFF;
        modAlt = MOD_OFF;
        modShift = MOD_OFF;
        modWin = MOD_OFF;
        ctrlModBtn.setBackground(pillDrawable(0xFF1E293B, 0xFF475569));
        altModBtn.setBackground(pillDrawable(0xFF1E293B, 0xFF475569));
        shiftModBtn.setBackground(pillDrawable(0xFF1E293B, 0xFF475569));
        winModBtn.setBackground(pillDrawable(0xFF1E293B, 0xFF475569));
    }

    private void sendRemoteKeyTap(int scanCode) {
        long h = viewerHandle;
        if (h == 0) return;
        NativeBridge.viewerSendKey(h, scanCode, true);
        NativeBridge.viewerSendKey(h, scanCode, false);
        releaseOnceModifiers();
    }

    private void initTouchController() {
        touchController = new TouchInputController(
                new TouchInputController.Sink() {
                    @Override
                    public void sendPointer(int normX, int normY) {
                        long h = viewerHandle;
                        if (h != 0) NativeBridge.viewerSendPointer(h, normX, normY);
                    }

                    @Override
                    public void sendRelativePointer(int dx, int dy) {
                        long h = viewerHandle;
                        if (h != 0) NativeBridge.viewerSendRelativePointer(h, dx, dy);
                    }

                    @Override
                    public void sendButton(int button, boolean pressed) {
                        long h = viewerHandle;
                        if (h != 0) NativeBridge.viewerSendButton(h, button, pressed);
                    }

                    @Override
                    public void sendWheel(int delta) {
                        long h = viewerHandle;
                        if (h != 0) NativeBridge.viewerSendWheel(h, delta);
                    }

                    @Override
                    public void sendReset() {
                        long h = viewerHandle;
                        if (h != 0) NativeBridge.viewerSendReset(h);
                        uiHandler.post(ViewerActivity.this::resetAllModifiersUi);
                    }

                    @Override
                    public void onOneShotRightClickConsumed() {
                        uiHandler.post(() -> {
                            if (rightClickBtn != null) styleSheetTile(rightClickBtn, false);
                        });
                    }

                    @Override
                    public void onViewportTransformChanged(float scale, float panX, float panY) {
                        uiHandler.post(() -> applyZoomTransform(scale, panX, panY));
                    }

                    @Override
                    public void onVirtualCursorMoved(int normX, int normY) {
                        uiHandler.post(() -> syncCursorOverlay());
                    }
                },
                new TouchInputController.Scheduler() {
                    @Override
                    public Object schedule(long delayMs, Runnable task) {
                        uiHandler.postDelayed(task, delayMs);
                        return task;
                    }

                    @Override
                    public void cancel(Object token) {
                        if (token instanceof Runnable) {
                            uiHandler.removeCallbacks((Runnable) token);
                        }
                    }
                });
    }

    private void applyZoomTransform(float scale, float panX, float panY) {
        surfaceView.setPivotX(surfaceView.getWidth() * 0.5f);
        surfaceView.setPivotY(surfaceView.getHeight() * 0.5f);
        surfaceView.setScaleX(scale);
        surfaceView.setScaleY(scale);
        surfaceView.setTranslationX(panX);
        surfaceView.setTranslationY(panY);
        boolean moved = scale > 1.03f || Math.abs(panX) > 4f || Math.abs(panY) > 4f;
        zoomResetBtn.setVisibility(moved ? View.VISIBLE : View.GONE);
        syncCursorOverlay();
    }

    private void syncCursorOverlay() {
        if (cursorOverlay != null && touchController != null) {
            cursorOverlay.updateState(
                    touchController.getMode(),
                    cursorShape,
                    touchController.getCursorNormX(),
                    touchController.getCursorNormY(),
                    videoW,
                    videoH,
                    touchController.getScale(),
                    touchController.getPanX(),
                    touchController.getPanY(),
                    fitMode);
        }
    }

    private void setToolbarExpanded(boolean expand) {
        toolbarExpanded = expand;
        if (sheetBackdrop != null) {
            sheetBackdrop.setVisibility(expand ? View.VISIBLE : View.GONE);
        }
        if (floatingOrb != null) {
            uiHandler.removeCallbacks(orbDimTask);
            floatingOrb.animate().cancel();
            if (expand) {
                floatingOrb.setVisibility(View.INVISIBLE);
            } else {
                floatingOrb.setVisibility(View.VISIBLE);
                floatingOrb.setAlpha(1f);
                scheduleOrbDim();
            }
        }
        if (expand) {
            refreshControlSheetModeUi();
        }
    }

    private void toggleKeyBar() {
        keyBarVisible = !keyBarVisible;
        keyBarScroll.setVisibility(keyBarVisible ? View.VISIBLE : View.GONE);
        if (keyBarBtn != null) {
            styleSheetTile(keyBarBtn, keyBarVisible);
        }
    }

    private void toggleAudio() {
        audioEnabled = !audioEnabled;
        if (audioBtn != null) {
            audioBtn.setText(audioEnabled ? "声音开" : "已静音");
            styleSheetTile(audioBtn, !audioEnabled);
        }
        ViewerForegroundService.setAudioEnabled(audioEnabled);
    }

    private void toggleOrientationManual() {
        autoOrientation = false;
        landscapeLocked = !landscapeLocked;
        setRequestedOrientation(landscapeLocked
                ? ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
                : ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT);
    }

    private void applyAutoOrientation(int w, int h) {
        if (!autoOrientation || w <= 0 || h <= 0) {
            return;
        }
        boolean wantLandscape = w >= h;
        if (wantLandscape != landscapeLocked || getRequestedOrientation() == ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED) {
            landscapeLocked = wantLandscape;
            setRequestedOrientation(wantLandscape
                    ? ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
                    : ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT);
        }
    }

    private void openDisplayPicker() {
        long h = viewerHandle;
        if (h == 0) return;
        String json = NativeBridge.viewerDisplaysJson(h);
        if (json == null || json.isEmpty()) {
            NativeBridge.viewerSelectNextDisplay(h);
            return;
        }
        try {
            JSONObject obj = new JSONObject(json);
            String active = obj.optString("active", "");
            JSONArray arr = obj.optJSONArray("displays");
            if (arr == null || arr.length() <= 1) {
                NativeBridge.viewerSelectNextDisplay(h);
                Toast.makeText(this, "远端当前仅检测到 1 个显示器", Toast.LENGTH_SHORT).show();
                return;
            }
            List<String> names = new ArrayList<>();
            List<String> labels = new ArrayList<>();
            for (int i = 0; i < arr.length(); i++) {
                JSONObject d = arr.getJSONObject(i);
                String name = d.optString("name");
                int dw = d.optInt("width");
                int dh = d.optInt("height");
                boolean isAct = name.equalsIgnoreCase(active);
                names.add(name);
                labels.add((isAct ? "✓ " : "   ") + name + " (" + dw + "×" + dh + ")");
            }
            new AlertDialog.Builder(this)
                    .setTitle("选择远端显示器")
                    .setItems(labels.toArray(new String[0]), (dlg, which) -> {
                        if (which >= 0 && which < names.size()) {
                            NativeBridge.viewerSelectDisplay(h, names.get(which));
                        }
                    })
                    .show();
        } catch (Throwable ignored) {
            NativeBridge.viewerSelectNextDisplay(h);
        }
    }

    private void requestFitResolution() {
        long h = viewerHandle;
        if (h == 0) {
            return;
        }
        int baseW = rootW;
        int baseH = rootH;
        if (baseW < 320 || baseH < 240) {
            int[] screen = getPhysicalScreenSize();
            baseW = Math.max(screen[0], screen[1]);
            baseH = Math.min(screen[0], screen[1]);
        }
        int[] target = ViewportMath.computeAutoResolution(baseW, baseH);
        if (target != null) {
            int scalePct = Math.max(100, Math.min(350, Math.round(getResources().getDisplayMetrics().density * 100f)));
            NativeBridge.viewerRequestResolution(h, target[0], target[1], scalePct);
            Toast.makeText(this, "已请求远端调整至 " + target[0] + "×" + target[1], Toast.LENGTH_SHORT).show();
        }
    }

    private void showSoftKeyboard() {
        imeView.requestFocus();
        InputMethodManager imm = (InputMethodManager) getSystemService(Context.INPUT_METHOD_SERVICE);
        if (imm != null) {
            imm.showSoftInput(imeView, InputMethodManager.SHOW_FORCED);
        }
    }

    private void registerClipboardListener() {
        clipboardManager = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
        if (clipboardManager == null) {
            return;
        }
        clipListener = () -> pushLocalClipboardNow(false);
        clipboardManager.addPrimaryClipChangedListener(clipListener);
    }

    private void pushLocalClipboardNow(boolean showToast) {
        long h = viewerHandle;
        if (h == 0 || clipboardManager == null) {
            return;
        }
        try {
            ClipData clip = clipboardManager.getPrimaryClip();
            if (clip == null || clip.getItemCount() == 0) {
                if (showToast) Toast.makeText(this, "手机剪贴板为空", Toast.LENGTH_SHORT).show();
                return;
            }
            CharSequence seq = clip.getItemAt(0).coerceToText(this);
            if (seq == null || seq.length() == 0) {
                if (showToast) Toast.makeText(this, "手机剪贴板无纯文本", Toast.LENGTH_SHORT).show();
                return;
            }
            String text = seq.toString();
            if (!text.equals(lastClipboardSynced) || showToast) {
                lastClipboardSynced = text;
                NativeBridge.viewerOfferClipboard(h, text);
                if (showToast) {
                    Toast.makeText(this, "已同步剪贴板到远端", Toast.LENGTH_SHORT).show();
                }
            }
        } catch (Throwable ignored) {
        }
    }

    private void applyRemoteClipboardIfAny(long h) {
        String text = NativeBridge.viewerTakeClipboard(h);
        if (text == null || text.isEmpty() || text.equals(lastClipboardSynced)) {
            return;
        }
        if (clipboardManager == null) {
            clipboardManager = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
        }
        if (clipboardManager != null) {
            try {
                lastClipboardSynced = text;
                clipboardManager.setPrimaryClip(ClipData.newPlainText("MoraLink", text));
            } catch (Throwable ignored) {
            }
        }
    }

    private String defaultConnectingSubtitle() {
        return linkLabel.isEmpty()
                ? ("正在建立 " + reqFps + "fps 加密低延迟通道")
                : (linkLabel + " · " + reqFps + "fps 硬件解码");
    }

    private void showConnectingLoading() {
        sessionErrorDisplayed = false;
        if (connectingText != null) {
            connectingText.setTextColor(0xFFF1F5F9);
            connectingText.setText("正在连接 " + (targetName.isEmpty() ? "远端设备" : targetName) + "…");
        }
        if (connectingSub != null) {
            connectingSub.setTextColor(0xFF94A3B8);
            connectingSub.setText(defaultConnectingSubtitle());
        }
        if (connectingActionRow != null) {
            connectingActionRow.setVisibility(View.GONE);
        }
        if (connectingCard != null) {
            connectingCard.setVisibility(View.VISIBLE);
        }
    }

    private void showConnectingError(String title, String detail) {
        sessionErrorDisplayed = true;
        if (connectingText != null) {
            connectingText.setTextColor(0xFFFCA5A5);
            connectingText.setText(title);
        }
        if (connectingSub != null) {
            connectingSub.setTextColor(0xFFCBD5E1);
            connectingSub.setText(detail != null && !detail.isEmpty() ? detail : "请检查远端设备在线状态与网络通道");
        }
        if (connectingActionRow != null) {
            connectingActionRow.setVisibility(View.VISIBLE);
        }
        if (connectingCard != null) {
            connectingCard.setVisibility(View.VISIBLE);
        }
    }

    private void retryConnection() {
        Log.i(TAG, "User requested reconnect addr=" + targetAddr);
        stopDecodeThread();
        viewerHandle = 0;
        firstFrameRendered = false;
        showConnectingLoading();
        ensureServiceSession();
        ViewerForegroundService.setUiListener(this);
    }

    @Override
    public void onSessionReady(long handle) {
        uiHandler.post(() -> {
            if (!uiAlive) return;
            sessionErrorDisplayed = false;
            viewerHandle = handle;
            long[] s = new long[13];
            if (NativeBridge.viewerStats(handle, s) && s[0] > 0 && s[1] > 0) {
                videoW = (int) s[0];
                videoH = (int) s[1];
                if (s[2] > 0) {
                    videoFps = (int) Math.max(15, Math.min(240, s[2]));
                }
                synchronized (renderLock) {
                    applySurfaceFrameRateLocked(activeSurface, videoFps);
                }
                applyAutoOrientation(videoW, videoH);
                updateSurfaceLayout();
            }
            startDecodeThread(handle);
            NativeBridge.viewerRequestIdr(handle);
        });
    }

    @Override
    public void onSessionFailed(String error) {
        Log.e(TAG, "onSessionFailed addr=" + targetAddr + " error=" + error);
        uiHandler.post(() -> {
            if (!uiAlive) return;
            Toast.makeText(ViewerActivity.this, error, Toast.LENGTH_LONG).show();
            showConnectingError("原生串流连接失败", error + "\n目标地址: " + targetAddr);
        });
    }

    @Override
    public void onSessionEnded() {
        Log.w(TAG, "onSessionEnded addr=" + targetAddr + " firstFrame=" + firstFrameRendered
                + " errDisplayed=" + sessionErrorDisplayed);
        viewerHandle = 0;
        decodingActive = false;
        uiHandler.post(() -> {
            if (!uiAlive) return;
            if (sessionErrorDisplayed) {
                return;
            }
            Toast.makeText(ViewerActivity.this, "连接已断开", Toast.LENGTH_SHORT).show();
            if (!firstFrameRendered) {
                showConnectingError("连接已断开", "尚未收到首帧画面，可点击重试或返回切换网页串流");
            } else {
                finish();
            }
        });
    }

    private void startDecodeThread(long handle) {
        stopDecodeThread();
        decodingActive = true;
        decodeThread = new Thread(() -> decodeLoop(handle), "moralink-hw-dec");
        ViewerForegroundService.registerDecodeThread(decodeThread);
        decodeThread.start();
    }

    private void stopDecodeThread() {
        decodingActive = false;
        Thread dt = decodeThread;
        decodeThread = null;
        if (dt != null && dt != Thread.currentThread()) {
            dt.interrupt();
            try { dt.join(1500); } catch (InterruptedException ignored) { Thread.currentThread().interrupt(); }
            ViewerForegroundService.clearDecodeThread(dt);
        }
    }

    private void decodeLoop(long handle) {
        try {
            android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_URGENT_DISPLAY);
        } catch (Throwable ignored) {
        }
        ByteBuffer auBuf = ByteBuffer.allocateDirect(MAX_AU_BYTES);
        long[] meta = new long[6];
        MediaCodec.BufferInfo outInfo = new MediaCodec.BufferInfo();
        int inFlightFrames = 0;

        while (decodingActive && uiAlive && viewerHandle == handle) {
            int popTimeoutMs = inFlightFrames > 0 ? 1 : 15;
            int len = NativeBridge.viewerPopVideo(handle, auBuf, meta, popTimeoutMs);
            if (len == -1) {
                Log.w(TAG, "decodeLoop received EOF (len=-1) addr=" + targetAddr + " firstFrame=" + firstFrameRendered);
                viewerHandle = 0;
                uiHandler.post(() -> {
                    if (uiAlive) {
                        ViewerForegroundService.disconnect(ViewerActivity.this);
                        if (!firstFrameRendered) {
                            showConnectingError("连接已中断", "视频流在首帧前断开，请重试或返回使用网页串流");
                        } else {
                            finish();
                        }
                    }
                });
                break;
            }
            if (len <= 0) {
                synchronized (renderLock) {
                    if (decoder != null) {
                        int drained = drainDecoderOutputsLocked(decoder, outInfo, inFlightFrames > 0 ? 2_000 : 0);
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
            int h = (int) meta[3];
            int configGen = (int) meta[4];
            boolean isIdr = meta[5] != 0;

            if (w > 0 && h > 0 && (w != videoW || h != videoH)) {
                videoW = w;
                videoH = h;
                uiHandler.post(() -> {
                    applyAutoOrientation(videoW, videoH);
                    updateSurfaceLayout();
                });
            }

            long decStartNs = System.nanoTime();
            synchronized (renderLock) {
                if (activeSurface == null || !activeSurface.isValid()) {
                    releaseDecoderLocked();
                    inFlightFrames = 0;
                    continue;
                }
                if (decoder == null || codecConfigGen != configGen || codecW != w || codecH != h) {
                    if (!isIdr) {
                        requestIdrThrottled(handle);
                        continue;
                    }
                    byte[] auBytes = new byte[len];
                    auBuf.position(0);
                    auBuf.limit(len);
                    auBuf.get(auBytes);
                    byte[][] csd = NativeBridge.extractSpsPps(auBytes);
                    if (csd == null || csd.length < 2) {
                        requestIdrThrottled(handle);
                        continue;
                    }
                    releaseDecoderLocked();
                    inFlightFrames = 0;
                    try {
                        decoder = createHardwareAvcDecoder(w, h, csd[0], csd[1], activeSurface);
                        codecConfigGen = configGen;
                        codecW = w;
                        codecH = h;
                    } catch (Throwable t) {
                        Log.e(TAG, "Hardware AVC decoder init failed w=" + w + " h=" + h, t);
                        final String errMsg = "硬件解码初始化失败（已禁止软解回退）: " + t.getMessage();
                        uiHandler.post(() -> {
                            Toast.makeText(ViewerActivity.this, errMsg, Toast.LENGTH_LONG).show();
                            viewerHandle = 0;
                            ViewerForegroundService.disconnect(ViewerActivity.this);
                            showConnectingError("硬件解码初始化失败", errMsg);
                        });
                        break;
                    }
                }

                try {
                    // Pre-drain ready decoded frames so Surface output slots never block input dequeue.
                    int preDrained = drainDecoderOutputsLocked(decoder, outInfo, 0);
                    inFlightFrames = Math.max(0, inFlightFrames - preDrained);

                    int inIdx = decoder.dequeueInputBuffer(8_000);
                    if (inIdx < 0) {
                        int midDrained = drainDecoderOutputsLocked(decoder, outInfo, 2_000);
                        inFlightFrames = Math.max(0, inFlightFrames - midDrained);
                        inIdx = decoder.dequeueInputBuffer(4_000);
                    }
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
                            int drained = drainDecoderOutputsLocked(decoder, outInfo, 400);
                            inFlightFrames = Math.max(0, inFlightFrames - drained);
                            long decodeUs = Math.max(0L, (System.nanoTime() - decStartNs) / 1000L);
                            NativeBridge.viewerMarkDecoded(handle, frameId, decodeUs);
                        } else {
                            decoder.queueInputBuffer(inIdx, 0, 0, 0, 0);
                            requestIdrThrottled(handle);
                        }
                    } else {
                        // Never silently drop a P-frame without resyncing GOP via IDR.
                        requestIdrThrottled(handle);
                    }
                } catch (Throwable ignored) {
                    releaseDecoderLocked();
                    inFlightFrames = 0;
                    requestIdrThrottled(handle);
                }
            }
        }

        synchronized (renderLock) {
            releaseDecoderLocked();
        }
        ViewerForegroundService.clearDecodeThread(Thread.currentThread());
    }

    private int drainDecoderOutputsLocked(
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

    private static MediaCodec createHardwareAvcDecoder(
            int w, int h, byte[] sps, byte[] pps, Surface surface) throws IOException {
        String hwName = HostForegroundService.findHardwareCodecName(MediaFormat.MIMETYPE_VIDEO_AVC, false);
        if (hwName == null) {
            throw new IOException("未找到硬件 H.264 解码器");
        }
        MediaCodec codec = MediaCodec.createByCodecName(hwName);
        MediaFormat fmt = buildDecoderFormat(w, h, sps, pps, true);
        try {
            codec.configure(fmt, surface, null, 0);
            codec.start();
            return codec;
        } catch (Throwable firstErr) {
            codec.release();
            MediaCodec retry = MediaCodec.createByCodecName(hwName);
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

    private void releaseDecoderLocked() {
        if (decoder != null) {
            try { decoder.stop(); } catch (Throwable ignored) {}
            try { decoder.release(); } catch (Throwable ignored) {}
            decoder = null;
        }
        codecConfigGen = -1;
        codecW = 0;
        codecH = 0;
    }

    private void requestIdrThrottled(long handle) {
        long now = System.currentTimeMillis();
        if (now - lastIdrRequestMs >= 250) {
            lastIdrRequestMs = now;
            NativeBridge.viewerRequestIdr(handle);
        }
    }

    private void updateSurfaceLayout() {
        if (rootW <= 0 || rootH <= 0 || videoW <= 0 || videoH <= 0) {
            return;
        }
        int[] rect = ViewportMath.computeBaseRect(rootW, rootH, videoW, videoH, fitMode);
        FrameLayout.LayoutParams lp = new FrameLayout.LayoutParams(rect[2], rect[3], Gravity.CENTER);
        surfaceView.setLayoutParams(lp);
        if (touchController != null) {
            touchController.setFitMode(fitMode);
            touchController.reclampZoom(rootW, rootH, videoW, videoH);
        }
        syncCursorOverlay();
    }

    private final Runnable hudUpdater = new Runnable() {
        @Override
        public void run() {
            if (!uiAlive) {
                return;
            }
            long h = viewerHandle;
            if (h != 0) {
                long[] s = new long[13];
                if (NativeBridge.viewerStats(h, s)) {
                    long nowMs = System.currentTimeMillis();
                    long decoded = s[5];
                    long fpsEst = 0;
                    if (prevStatsTimeMs > 0 && nowMs > prevStatsTimeMs) {
                        fpsEst = Math.round(((decoded - prevStatsFrames) * 1000.0) / (nowMs - prevStatsTimeMs));
                    }
                    prevStatsFrames = decoded;
                    prevStatsTimeMs = nowMs;
                    if (s[2] > 0) {
                        int negotiatedFps = (int) Math.max(15, Math.min(240, s[2]));
                        if (negotiatedFps != videoFps) {
                            videoFps = negotiatedFps;
                            synchronized (renderLock) {
                                applySurfaceFrameRateLocked(activeSurface, videoFps);
                            }
                        }
                    }
                    String rtt = s[9] >= 0 ? (s[9] + "ms") : "--";
                    String suffix = linkLabel.isEmpty() ? "" : (" · " + linkLabel);
                    hudText.setText(s[0] + "×" + s[1] + " · " + fpsEst + "fps · " + rtt + suffix);
                    if (orbLabel != null) {
                        orbLabel.setText(s[9] >= 0 ? (s[9] + "ms") : "控台");
                    }
                    if (orbDot != null) {
                        int dotColor = s[9] < 0
                                ? 0xFFF59E0B
                                : (s[9] <= 45 ? 0xFF10B981 : (s[9] <= 110 ? 0xFF38BDF8 : 0xFFF59E0B));
                        orbDot.setBackground(circleDrawable(dotColor));
                    }
                    if (!firstFrameRendered && decoded > 0) {
                        firstFrameRendered = true;
                        if (connectingCard != null) {
                            connectingCard.setVisibility(View.GONE);
                        }
                    }
                    if (!userOverrodePlatformUi && targetPlatform.isEmpty() && s[0] > 0 && s[1] > 0) {
                        boolean portraitRemote = s[1] > s[0];
                        if (portraitRemote != remoteAndroidUi) {
                            remoteAndroidUi = portraitRemote;
                            refreshControlSheetModeUi();
                        }
                    }
                    int nextShape = (int) s[11];
                    if (nextShape != cursorShape) {
                        cursorShape = nextShape;
                        syncCursorOverlay();
                    }
                    if (s[12] != 0) {
                        applyRemoteClipboardIfAny(h);
                    }
                }
            }
            uiHandler.postDelayed(this, 450);
        }
    };

    private void disconnectAndExit() {
        viewerHandle = 0;
        stopDecodeThread();
        ViewerForegroundService.disconnect(this);
        finish();
    }

    private void applySurfaceFrameRateLocked(Surface surface, int fps) {
        if (surface == null || !surface.isValid() || fps <= 0 || surfaceAppliedFps == fps) {
            return;
        }
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                surface.setFrameRate(
                        (float) fps,
                        Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE,
                        Surface.CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS);
                surfaceAppliedFps = fps;
            } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                surface.setFrameRate((float) fps, Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE);
                surfaceAppliedFps = fps;
            }
        } catch (Throwable ignored) {
        }
    }

    @Override
    public void surfaceCreated(SurfaceHolder holder) {
        synchronized (renderLock) {
            activeSurface = holder.getSurface();
            surfaceAppliedFps = 0;
            applySurfaceFrameRateLocked(activeSurface, videoFps > 0 ? videoFps : reqFps);
        }
        long h = viewerHandle;
        if (h != 0) {
            NativeBridge.viewerRequestIdr(h);
        }
    }

    @Override
    public void surfaceChanged(SurfaceHolder holder, int format, int width, int height) {
        synchronized (renderLock) {
            activeSurface = holder.getSurface();
            applySurfaceFrameRateLocked(activeSurface, videoFps > 0 ? videoFps : reqFps);
        }
    }

    @Override
    public void surfaceDestroyed(SurfaceHolder holder) {
        synchronized (renderLock) {
            activeSurface = null;
            surfaceAppliedFps = 0;
            releaseDecoderLocked();
        }
    }

    @Override
    public boolean onKeyDown(int keyCode, KeyEvent event) {
        if (keyCode == KeyEvent.KEYCODE_BACK) {
            handleBackKey();
            return true;
        }
        long h = viewerHandle;
        int scan = ScanCodeMap.fromAndroidKeyCode(keyCode);
        if (h != 0 && scan != 0 && event.getRepeatCount() == 0) {
            NativeBridge.viewerSendKey(h, scan, true);
            return true;
        }
        return super.onKeyDown(keyCode, event);
    }

    @Override
    public boolean onKeyUp(int keyCode, KeyEvent event) {
        if (keyCode == KeyEvent.KEYCODE_BACK) {
            return true;
        }
        long h = viewerHandle;
        int scan = ScanCodeMap.fromAndroidKeyCode(keyCode);
        if (h != 0 && scan != 0) {
            NativeBridge.viewerSendKey(h, scan, false);
            if (scan != 0x001d && scan != 0x0038 && scan != 0x002a && scan != 0xe05b) {
                releaseOnceModifiers();
            }
            return true;
        }
        return super.onKeyUp(keyCode, event);
    }

    @Override
    public void onBackPressed() {
        handleBackKey();
    }

    private void handleBackKey() {
        if (toolbarExpanded) {
            setToolbarExpanded(false);
            return;
        }
        if (keyBarVisible) {
            toggleKeyBar();
            return;
        }
        long now = System.currentTimeMillis();
        if (now - lastBackPressMs < 1800) {
            // 返回主页（保持后台保活）；要彻底断开可在控台点「断开」
            finish();
            return;
        }
        lastBackPressMs = now;
        setToolbarExpanded(true);
        Toast.makeText(this, "再按一次返回主页（连接将在后台保持）", Toast.LENGTH_SHORT).show();
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus) {
            applyImmersiveMode();
            pushLocalClipboardNow(false);
        }
    }

    @Override
    protected void onPause() {
        super.onPause();
        if (touchController != null) {
            touchController.cancelAll();
        } else if (viewerHandle != 0) {
            NativeBridge.viewerSendReset(viewerHandle);
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        applyImmersiveMode();
    }

    @Override
    protected void onDestroy() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && backInvokedCallback != null) {
            try {
                getOnBackInvokedDispatcher().unregisterOnBackInvokedCallback(backInvokedCallback);
            } catch (Throwable ignored) {}
            backInvokedCallback = null;
        }
        uiAlive = false;
        uiHandler.removeCallbacksAndMessages(null);
        ViewerForegroundService.setUiListener(null);
        if (clipboardManager != null && clipListener != null) {
            try { clipboardManager.removePrimaryClipChangedListener(clipListener); } catch (Throwable ignored) {}
            clipListener = null;
        }
        stopDecodeThread();
        synchronized (renderLock) {
            releaseDecoderLocked();
        }
        super.onDestroy();
    }

    @SuppressWarnings("deprecation")
    private void applyImmersiveMode() {
        applyDisplayCutoutEdgeToEdge();
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            WindowInsetsController ctrl = getWindow().getInsetsController();
            if (ctrl != null) {
                ctrl.hide(WindowInsets.Type.statusBars() | WindowInsets.Type.navigationBars());
                ctrl.setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
            }
        } else {
            getWindow().getDecorView().setSystemUiVisibility(
                    View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                            | View.SYSTEM_UI_FLAG_FULLSCREEN
                            | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                            | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                            | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
                            | View.SYSTEM_UI_FLAG_LAYOUT_STABLE);
        }
    }

    private boolean handleTouch(MotionEvent ev) {
        if (touchController == null) {
            return false;
        }
        int action = ev.getActionMasked();
        int count = ev.getPointerCount();
        float x0 = ev.getX(0);
        float y0 = ev.getY(0);
        float x1 = count >= 2 ? ev.getX(1) : x0;
        float y1 = count >= 2 ? ev.getY(1) : y0;
        touchController.onTouch(action, count, x0, y0, x1, y1, rootW, rootH, videoW, videoH);
        return true;
    }

    private Button addTileToRow(LinearLayout row, String label, boolean active, Runnable onClick) {
        Button b = new Button(this);
        b.setAllCaps(false);
        b.setText(label);
        b.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f);
        b.setTextColor(0xFFF1F5F9);
        b.setMinWidth(0);
        b.setMinimumWidth(0);
        b.setMinHeight(0);
        b.setMinimumHeight(0);
        b.setPadding(dp(4), dp(10), dp(4), dp(10));
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(0, dp(46), 1f);
        if (row.getChildCount() > 0) {
            lp.leftMargin = dp(8);
        }
        b.setLayoutParams(lp);
        styleSheetTile(b, active);
        b.setOnClickListener(v -> onClick.run());
        row.addView(b);
        return b;
    }

    private void styleSheetTile(Button b, boolean active) {
        int bg = active ? 0xFF2563EB : 0xFF1A2233;
        int border = active ? 0xFF60A5FA : 0xFF2A364D;
        b.setBackground(roundedDrawable(bg, border, dp(14)));
    }

    private TextView makeSegmentItem(String label) {
        TextView tv = new TextView(this);
        tv.setText(label);
        tv.setGravity(Gravity.CENTER);
        tv.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f);
        tv.setTypeface(null, Typeface.BOLD);
        return tv;
    }

    private void styleSegmentItem(TextView tv, boolean active) {
        if (tv == null) return;
        tv.setTextColor(active ? 0xFFFFFFFF : 0xFF94A3B8);
        tv.setBackground(active
                ? roundedDrawable(0xFF2563EB, 0xFF3B82F6, dp(11))
                : null);
    }

    private Button makeSheetPillButton(String text, boolean danger) {
        Button b = new Button(this);
        b.setAllCaps(false);
        b.setText(text);
        b.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f);
        b.setTypeface(null, Typeface.BOLD);
        b.setTextColor(Color.WHITE);
        b.setMinWidth(0);
        b.setMinimumWidth(0);
        b.setMinHeight(0);
        b.setMinimumHeight(0);
        b.setPadding(dp(14), 0, dp(14), 0);
        b.setBackground(roundedDrawable(
                danger ? 0xFFDC2626 : 0xFF2563EB,
                danger ? 0xFFEF4444 : 0xFF60A5FA,
                dp(17)));
        return b;
    }

    private Button makeCompactChip(String text, int fillColor, int strokeColor) {
        Button b = new Button(this);
        b.setAllCaps(false);
        b.setText(text);
        b.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        b.setTypeface(null, Typeface.BOLD);
        b.setTextColor(Color.WHITE);
        b.setMinWidth(0);
        b.setMinimumWidth(0);
        b.setMinHeight(0);
        b.setMinimumHeight(0);
        b.setPadding(dp(14), dp(7), dp(14), dp(7));
        b.setBackground(roundedDrawable(fillColor, strokeColor, dp(18)));
        return b;
    }

    private GradientDrawable roundedDrawable(int fillColor, int strokeColor, int radiusPx) {
        GradientDrawable d = new GradientDrawable();
        d.setColor(fillColor);
        d.setCornerRadius(radiusPx);
        if (strokeColor != 0) {
            d.setStroke(dp(1), strokeColor);
        }
        return d;
    }

    private GradientDrawable circleDrawable(int fillColor) {
        GradientDrawable d = new GradientDrawable();
        d.setShape(GradientDrawable.OVAL);
        d.setColor(fillColor);
        return d;
    }

    private GradientDrawable pillDrawable(int fillColor, int strokeColor) {
        return roundedDrawable(fillColor, strokeColor, dp(14));
    }

    private int dp(int v) {
        return Math.round(v * getResources().getDisplayMetrics().density);
    }

    private void commitImeText(CharSequence text) {
        long h = viewerHandle;
        if (h == 0 || text == null || text.length() == 0) {
            return;
        }
        boolean asciiOnly = true;
        for (int i = 0; i < text.length(); i++) {
            if (ScanCodeMap.fromUnicodeChar(text.charAt(i)) == null) {
                asciiOnly = false;
                break;
            }
        }
        if (asciiOnly) {
            for (int i = 0; i < text.length(); i++) {
                sendAsciiChar(text.charAt(i));
            }
            return;
        }
        // 含中文/Unicode：经 ClipboardSync + ACK 后直接派发 Ctrl+V 上屏
        NativeBridge.viewerPasteText(h, text.toString());
    }

    private void sendAsciiChar(char ch) {
        long h = viewerHandle;
        if (h == 0) {
            return;
        }
        int[] mapped = ScanCodeMap.fromUnicodeChar(ch);
        if (mapped == null) {
            return;
        }
        int scan = mapped[0];
        boolean shift = mapped[1] != 0 && modShift == MOD_OFF;
        if (shift) {
            NativeBridge.viewerSendKey(h, ScanCodeMap.SHIFT_LEFT, true);
        }
        NativeBridge.viewerSendKey(h, scan, true);
        NativeBridge.viewerSendKey(h, scan, false);
        if (shift) {
            NativeBridge.viewerSendKey(h, ScanCodeMap.SHIFT_LEFT, false);
        }
        releaseOnceModifiers();
    }

    private final class ImeBridgeView extends View {
        ImeBridgeView(Context context) {
            super(context);
            setFocusable(true);
            setFocusableInTouchMode(true);
        }

        @Override
        public boolean onCheckIsTextEditor() {
            return true;
        }

        @Override
        public InputConnection onCreateInputConnection(EditorInfo outAttrs) {
            outAttrs.inputType = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS;
            outAttrs.imeOptions = EditorInfo.IME_ACTION_SEND | EditorInfo.IME_FLAG_NO_FULLSCREEN;
            return new BaseInputConnection(this, false) {
                @Override
                public boolean commitText(CharSequence text, int newCursorPosition) {
                    commitImeText(text);
                    return true;
                }

                @Override
                public boolean deleteSurroundingText(int beforeLength, int afterLength) {
                    long h = viewerHandle;
                    if (h != 0) {
                        for (int i = 0; i < beforeLength; i++) {
                            sendRemoteKeyTap(0x000e);
                        }
                    }
                    return true;
                }

                @Override
                public boolean sendKeyEvent(KeyEvent event) {
                    long h = viewerHandle;
                    int scan = ScanCodeMap.fromAndroidKeyCode(event.getKeyCode());
                    if (h != 0 && scan != 0) {
                        if (event.getAction() == KeyEvent.ACTION_DOWN) {
                            NativeBridge.viewerSendKey(h, scan, true);
                            return true;
                        } else if (event.getAction() == KeyEvent.ACTION_UP) {
                            NativeBridge.viewerSendKey(h, scan, false);
                            releaseOnceModifiers();
                            return true;
                        }
                    }
                    return super.sendKeyEvent(event);
                }

                @Override
                public boolean performEditorAction(int actionCode) {
                    sendRemoteKeyTap(0x001c);
                    return true;
                }
            };
        }
    }
}
