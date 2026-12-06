package ai.astmora.moralink;

import android.app.Activity;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.text.InputType;
import android.text.TextUtils;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.HapticFeedbackConstants;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.View;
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
import android.widget.SeekBar;
import android.widget.TextView;
import android.widget.Toast;

/**
 * Screenless Wireless Trackpad & Keyboard Activity:
 * Connects to a remote Windows/Linux PC in `input_only` mode (zero video/audio streaming,
 * ultra-low-latency relative mouse, physical-style mouse buttons, one-handed scroll rail,
 * sticky PC modifiers, virtual nav/Fn keypad, system IME Chinese/English input, and clipboard sync).
 */
public class TrackpadActivity extends Activity implements ViewerForegroundService.SessionListener {
    public static final String EXTRA_ADDR = "addr";
    public static final String EXTRA_TARGET_NAME = "target_name";
    public static final String EXTRA_TARGET_PLATFORM = "target_platform";
    public static final String EXTRA_LINK_LABEL = "link_label";

    private static final String PREFS_NAME = "moralink_trackpad_prefs";
    private static final String PREF_SENSITIVITY = "sensitivity";
    private static final String PREF_SCROLL_SENSITIVITY = "scroll_sensitivity";
    private static final String PREF_NATURAL_SCROLL = "natural_scroll";
    private static final String PREF_HAPTIC = "haptic";

    private static final int MOD_OFF = 0;
    private static final int MOD_ONCE = 1;
    private static final int MOD_LOCKED = 2;

    private static final int COLOR_BG = 0xFF070B14;
    private static final int COLOR_SURFACE = 0xFF0F172A;
    private static final int COLOR_PAD_BG = 0xFF0D1424;
    private static final int COLOR_PAD_BORDER = 0xFF1E293B;
    private static final int COLOR_CARD = 0xFF131C31;
    private static final int COLOR_BORDER = 0xFF24324A;
    private static final int COLOR_ACCENT = 0xFF2563EB;
    private static final int COLOR_ACCENT_SOFT = 0xFF1D4ED8;
    private static final int COLOR_TEXT = 0xFFF8FAFC;
    private static final int COLOR_MUTED = 0xFF94A3B8;

    private final Handler uiHandler = new Handler(Looper.getMainLooper());

    private LinearLayout rootColumn;
    private View statusDot;
    private TextView titleView;
    private TextView statusSubView;
    private TextView padHintView;
    private TextView dragBadgeView;
    private TouchVisualOverlay padVisualOverlay;
    private LinearLayout settingsPanel;
    private LinearLayout fnPadPanel;
    private Button settingsToggleBtn;
    private Button fnPadToggleBtn;
    private Button naturalScrollBtn;
    private Button hapticBtn;
    private TextView sensValueView;
    private TextView scrollValueView;
    private Button ctrlModBtn;
    private Button altModBtn;
    private Button shiftModBtn;
    private Button winModBtn;
    private ImeBridgeView imeView;

    private volatile boolean uiAlive = false;
    private volatile long viewerHandle = 0;

    private String targetAddr = "";
    private String targetName = "";
    private String targetPlatform = "";
    private String linkLabel = "";

    private RelativeTrackpadController trackpadController;
    private boolean settingsVisible = false;
    private boolean fnPadVisible = false;
    private boolean hapticEnabled = true;
    private boolean hasTouchedPad = false;
    private long lastBackPressMs = 0;
    private String lastHeaderSub = "";
    private int lastHeaderDotColor = 0;
    private android.window.OnBackInvokedCallback backInvokedCallback;

    private int modCtrl = MOD_OFF;
    private int modAlt = MOD_OFF;
    private int modShift = MOD_OFF;
    private int modWin = MOD_OFF;

    private ClipboardManager clipboardManager;
    private ClipboardManager.OnPrimaryClipChangedListener clipListener;
    private volatile String lastClipboardSynced = "";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);

        initParamsFromIntentOrService(getIntent());
        if (targetAddr.isEmpty()) {
            finish();
            return;
        }

        initTrackpadController();
        buildUi();
        applySystemBars();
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
        String newAddr = intent != null ? intent.getStringExtra(EXTRA_ADDR) : null;
        if (newAddr != null && !newAddr.trim().isEmpty() && !newAddr.trim().equals(targetAddr)) {
            initParamsFromIntentOrService(intent);
            updateHeaderTexts("正在连接…", 0xFFF59E0B);
            ensureServiceSession();
            ViewerForegroundService.setUiListener(this);
        }
    }

    private void initParamsFromIntentOrService(Intent intent) {
        ViewerForegroundService.Snapshot snap = ViewerForegroundService.snapshot();
        String addrExtra = intent != null ? intent.getStringExtra(EXTRA_ADDR) : null;
        if (addrExtra != null && !addrExtra.trim().isEmpty()) {
            targetAddr = addrExtra.trim();
            String n = intent.getStringExtra(EXTRA_TARGET_NAME);
            targetName = n != null ? n.trim() : "";
            String p = intent.getStringExtra(EXTRA_TARGET_PLATFORM);
            targetPlatform = p != null ? p.trim().toLowerCase() : "";
            String ll = intent.getStringExtra(EXTRA_LINK_LABEL);
            linkLabel = ll != null ? ll.trim() : "";
        } else if (snap.active && snap.inputOnly) {
            targetAddr = snap.addr;
        } else {
            targetAddr = "";
        }
    }

    private void applySystemBars() {
        getWindow().setStatusBarColor(COLOR_SURFACE);
        getWindow().setNavigationBarColor(COLOR_SURFACE);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            getWindow().setDecorFitsSystemWindows(false);
            WindowInsetsController ctrl = getWindow().getInsetsController();
            if (ctrl != null) {
                int mask = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS
                        | WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
                ctrl.setSystemBarsAppearance(0, mask);
            }
        }
    }

    private void initTrackpadController() {
        SharedPreferences prefs = getSharedPreferences(PREFS_NAME, MODE_PRIVATE);
        float sens = prefs.getFloat(PREF_SENSITIVITY, 1.55f);
        float scrollSens = prefs.getFloat(PREF_SCROLL_SENSITIVITY, 1.2f);
        boolean natural = prefs.getBoolean(PREF_NATURAL_SCROLL, true);
        hapticEnabled = prefs.getBoolean(PREF_HAPTIC, true);

        float density = getResources().getDisplayMetrics().density;
        trackpadController = new RelativeTrackpadController(new RelativeTrackpadController.Sink() {
            @Override
            public void sendRelativePointer(int dx, int dy) {
                long h = viewerHandle;
                if (h != 0) {
                    NativeBridge.viewerSendRelativePointer(h, dx, dy);
                }
            }

            @Override
            public void sendButton(int button, boolean pressed) {
                long h = viewerHandle;
                if (h != 0) {
                    NativeBridge.viewerSendButton(h, button, pressed);
                }
            }

            @Override
            public void sendWheel(int delta) {
                long h = viewerHandle;
                if (h != 0) {
                    NativeBridge.viewerSendWheel(h, delta);
                }
            }

            @Override
            public void sendReset() {
                long h = viewerHandle;
                if (h != 0) {
                    NativeBridge.viewerSendReset(h);
                }
            }

            @Override
            public void onHaptic(int kind) {
                if (!hapticEnabled || rootColumn == null) {
                    return;
                }
                int feedback = kind == RelativeTrackpadController.HAPTIC_SCROLL_TICK
                        ? HapticFeedbackConstants.CLOCK_TICK
                        : (kind == RelativeTrackpadController.HAPTIC_DRAG_START
                                ? HapticFeedbackConstants.LONG_PRESS
                                : HapticFeedbackConstants.KEYBOARD_TAP);
                rootColumn.performHapticFeedback(feedback);
            }

            @Override
            public void onDragStateChanged(boolean dragging) {
                uiHandler.post(() -> {
                    if (dragBadgeView != null) {
                        dragBadgeView.setVisibility(dragging ? View.VISIBLE : View.GONE);
                    }
                });
            }
        }, density);
        trackpadController.setSensitivity(sens);
        trackpadController.setScrollSensitivity(scrollSens);
        trackpadController.setNaturalScroll(natural);
    }

    private void ensureServiceSession() {
        ViewerForegroundService.Snapshot snap = ViewerForegroundService.snapshot();
        if (snap.active && snap.inputOnly && snap.addr.equals(targetAddr)) {
            return;
        }
        Intent svc = new Intent(this, ViewerForegroundService.class);
        svc.setAction(ViewerForegroundService.ACTION_CONNECT);
        svc.putExtra(ViewerForegroundService.EXTRA_ADDR, targetAddr);
        svc.putExtra(ViewerForegroundService.EXTRA_INPUT_ONLY, true);
        svc.putExtra(ViewerForegroundService.EXTRA_AUDIO, false);
        svc.putExtra(ViewerForegroundService.EXTRA_TARGET_NAME, targetName);
        startForegroundService(svc);
    }

    private void buildUi() {
        rootColumn = new LinearLayout(this);
        rootColumn.setOrientation(LinearLayout.VERTICAL);
        rootColumn.setBackgroundColor(COLOR_SURFACE);

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            rootColumn.setOnApplyWindowInsetsListener((v, insets) -> {
                android.graphics.Insets sys = insets.getInsets(WindowInsets.Type.systemBars());
                android.graphics.Insets ime = insets.getInsets(WindowInsets.Type.ime());
                int bottom = Math.max(sys.bottom, ime.bottom);
                v.setPadding(sys.left, sys.top, sys.right, bottom);
                return WindowInsets.CONSUMED;
            });
        }

        // Hidden IME bridge view so Android keyboard can type Chinese/English directly
        imeView = new ImeBridgeView(this);
        LinearLayout.LayoutParams imeLp = new LinearLayout.LayoutParams(1, 1);
        rootColumn.addView(imeView, imeLp);

        // 1. Top Header Bar
        rootColumn.addView(buildHeaderBar(), new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT));

        // 2. Collapsible Settings Strip (sensitivity, scroll, natural, haptic, switch to video)
        settingsPanel = buildSettingsPanel();
        settingsPanel.setVisibility(View.GONE);
        rootColumn.addView(settingsPanel, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT));

        // 3. Main Trackpad + Right-Edge Single-Finger Scroll Rail
        LinearLayout padContainer = new LinearLayout(this);
        padContainer.setOrientation(LinearLayout.HORIZONTAL);
        padContainer.setBackgroundColor(COLOR_BG);
        padContainer.setPadding(dp(12), dp(10), dp(12), dp(8));
        LinearLayout.LayoutParams padContainerLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, 0, 1.0f);
        rootColumn.addView(padContainer, padContainerLp);

        FrameLayout padCard = new FrameLayout(this);
        padCard.setBackground(roundedDrawable(COLOR_PAD_BG, COLOR_PAD_BORDER, dp(20)));
        padCard.setClipToOutline(true);
        padContainer.addView(padCard, new LinearLayout.LayoutParams(
                0, LinearLayout.LayoutParams.MATCH_PARENT, 1.0f));

        padVisualOverlay = new TouchVisualOverlay(this);
        padCard.addView(padVisualOverlay, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));

        padHintView = new TextView(this);
        padHintView.setText("触控板\n单指移动 · 轻点左键 · 双击拖拽\n双指右键/滚轮 · 三指中键");
        padHintView.setTextColor(0xFF475569);
        padHintView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f);
        padHintView.setGravity(Gravity.CENTER);
        padHintView.setLineSpacing(dp(4), 1.0f);
        padCard.addView(padHintView, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.CENTER));

        dragBadgeView = new TextView(this);
        dragBadgeView.setText("拖拽中 (按住左键)");
        dragBadgeView.setTextColor(0xFFDBEAFE);
        dragBadgeView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f);
        dragBadgeView.setTypeface(null, Typeface.BOLD);
        dragBadgeView.setPadding(dp(12), dp(5), dp(12), dp(5));
        dragBadgeView.setBackground(roundedDrawable(0xCC1D4ED8, 0xFF60A5FA, dp(12)));
        dragBadgeView.setVisibility(View.GONE);
        FrameLayout.LayoutParams dragLp = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP | Gravity.CENTER_HORIZONTAL);
        dragLp.topMargin = dp(12);
        padCard.addView(dragBadgeView, dragLp);

        padCard.setOnTouchListener((v, ev) -> {
            // Dispatch relative input FIRST with zero UI/rendering work ahead of the UDP send.
            int action = ev.getActionMasked();
            int count = ev.getPointerCount();
            float x0 = ev.getX(0);
            float y0 = ev.getY(0);
            float x1 = count >= 2 ? ev.getX(1) : x0;
            float y1 = count >= 2 ? ev.getY(1) : y0;
            trackpadController.onPadTouch(action, count, x0, y0, x1, y1);

            if (!hasTouchedPad) {
                hasTouchedPad = true;
                if (padHintView != null) {
                    padHintView.animate().alpha(0.22f).setDuration(300).start();
                }
            }
            if (padVisualOverlay != null) {
                padVisualOverlay.updateMotion(ev);
            }
            return true;
        });

        // Slim right-edge one-handed scroll strip
        FrameLayout scrollRail = new FrameLayout(this);
        scrollRail.setBackground(roundedDrawable(COLOR_CARD, COLOR_PAD_BORDER, dp(16)));
        LinearLayout.LayoutParams railLp = new LinearLayout.LayoutParams(
                dp(36), LinearLayout.LayoutParams.MATCH_PARENT);
        railLp.leftMargin = dp(8);
        padContainer.addView(scrollRail, railLp);

        TextView scrollRailLabel = new TextView(this);
        scrollRailLabel.setText("▲\n·\n·\n滚\n轮\n·\n·\n▼");
        scrollRailLabel.setTextColor(0xFF64748B);
        scrollRailLabel.setTextSize(TypedValue.COMPLEX_UNIT_SP, 10.5f);
        scrollRailLabel.setGravity(Gravity.CENTER);
        scrollRailLabel.setLineSpacing(dp(2), 1.0f);
        scrollRail.addView(scrollRailLabel, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.WRAP_CONTENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.CENTER));

        scrollRail.setOnTouchListener((v, ev) -> {
            int action = ev.getActionMasked();
            if (action == MotionEvent.ACTION_DOWN) {
                scrollRail.setBackground(roundedDrawable(0xFF172554, 0xFF3B82F6, dp(16)));
            } else if (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL) {
                scrollRail.setBackground(roundedDrawable(COLOR_CARD, COLOR_PAD_BORDER, dp(16)));
            }
            trackpadController.onScrollStripTouch(action, ev.getY());
            return true;
        });

        // 4. Physical-Style Left / Middle / Right Mouse Button Row
        rootColumn.addView(buildMouseButtonsRow(), new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT));

        // 5. Collapsible Virtual Navigation & Function Keypad Drawer
        fnPadPanel = buildVirtualKeypadPanel();
        fnPadPanel.setVisibility(View.GONE);
        rootColumn.addView(fnPadPanel, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT));

        // 6. Horizontal Sticky Modifier & Quick Shortcut Bar
        rootColumn.addView(buildShortcutKeyBar(), new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT));

        // 7. Bottom Primary Action Dock (System Keyboard / Nav Keypad / Clipboard)
        rootColumn.addView(buildBottomDock(), new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT));

        setContentView(rootColumn);
    }

    private LinearLayout buildHeaderBar() {
        LinearLayout bar = new LinearLayout(this);
        bar.setOrientation(LinearLayout.HORIZONTAL);
        bar.setGravity(Gravity.CENTER_VERTICAL);
        bar.setBackgroundColor(COLOR_SURFACE);
        bar.setPadding(dp(12), dp(10), dp(12), dp(10));

        LinearLayout infoCol = new LinearLayout(this);
        infoCol.setOrientation(LinearLayout.VERTICAL);
        bar.addView(infoCol, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1.0f));

        LinearLayout titleRow = new LinearLayout(this);
        titleRow.setOrientation(LinearLayout.HORIZONTAL);
        titleRow.setGravity(Gravity.CENTER_VERTICAL);
        infoCol.addView(titleRow);

        statusDot = new View(this);
        statusDot.setBackground(circleDrawable(0xFFF59E0B));
        LinearLayout.LayoutParams dotLp = new LinearLayout.LayoutParams(dp(8), dp(8));
        dotLp.rightMargin = dp(8);
        titleRow.addView(statusDot, dotLp);

        titleView = new TextView(this);
        titleView.setText(targetName.isEmpty() ? targetAddr : targetName);
        titleView.setTextColor(COLOR_TEXT);
        titleView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 15.5f);
        titleView.setTypeface(null, Typeface.BOLD);
        titleView.setSingleLine(true);
        titleView.setEllipsize(TextUtils.TruncateAt.END);
        titleRow.addView(titleView, new LinearLayout.LayoutParams(
                0, LinearLayout.LayoutParams.WRAP_CONTENT, 1.0f));

        statusSubView = new TextView(this);
        statusSubView.setText("正在建立无画面键鼠通道…");
        statusSubView.setTextColor(COLOR_MUTED);
        statusSubView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f);
        statusSubView.setSingleLine(true);
        statusSubView.setEllipsize(TextUtils.TruncateAt.END);
        LinearLayout.LayoutParams subLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        subLp.topMargin = dp(2);
        infoCol.addView(statusSubView, subLp);

        settingsToggleBtn = makeHeaderChip("调节", false);
        settingsToggleBtn.setOnClickListener(v -> toggleSettingsPanel());
        LinearLayout.LayoutParams setLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, dp(34));
        setLp.leftMargin = dp(6);
        bar.addView(settingsToggleBtn, setLp);

        Button disconnectBtn = makeHeaderChip("断开", true);
        disconnectBtn.setOnClickListener(v -> disconnectAndExit());
        LinearLayout.LayoutParams discLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, dp(34));
        discLp.leftMargin = dp(6);
        bar.addView(disconnectBtn, discLp);

        return bar;
    }

    private LinearLayout buildSettingsPanel() {
        LinearLayout panel = new LinearLayout(this);
        panel.setOrientation(LinearLayout.VERTICAL);
        panel.setBackgroundColor(0xFF0B1120);
        panel.setPadding(dp(14), dp(10), dp(14), dp(12));

        // Pointer sensitivity row
        LinearLayout sensRow = new LinearLayout(this);
        sensRow.setOrientation(LinearLayout.HORIZONTAL);
        sensRow.setGravity(Gravity.CENTER_VERTICAL);
        panel.addView(sensRow);

        TextView sensLabel = new TextView(this);
        sensLabel.setText("光标速度");
        sensLabel.setTextColor(COLOR_MUTED);
        sensLabel.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f);
        sensRow.addView(sensLabel, new LinearLayout.LayoutParams(dp(64), LinearLayout.LayoutParams.WRAP_CONTENT));

        SeekBar sensSeek = new SeekBar(this);
        sensSeek.setMax(30); // 0.5 .. 3.5 step 0.1
        sensSeek.setProgress(Math.round((trackpadController.getSensitivity() - 0.5f) * 10f));
        sensRow.addView(sensSeek, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1.0f));

        sensValueView = new TextView(this);
        sensValueView.setText(String.format("%.1fx", trackpadController.getSensitivity()));
        sensValueView.setTextColor(COLOR_TEXT);
        sensValueView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f);
        sensValueView.setGravity(Gravity.END);
        sensRow.addView(sensValueView, new LinearLayout.LayoutParams(dp(40), LinearLayout.LayoutParams.WRAP_CONTENT));

        sensSeek.setOnSeekBarChangeListener(new SeekBar.OnSeekBarChangeListener() {
            @Override
            public void onProgressChanged(SeekBar seekBar, int progress, boolean fromUser) {
                float val = 0.5f + progress * 0.1f;
                trackpadController.setSensitivity(val);
                sensValueView.setText(String.format("%.1fx", val));
                savePrefs();
            }
            @Override public void onStartTrackingTouch(SeekBar seekBar) {}
            @Override public void onStopTrackingTouch(SeekBar seekBar) {}
        });

        // Scroll sensitivity row
        LinearLayout scrollRow = new LinearLayout(this);
        scrollRow.setOrientation(LinearLayout.HORIZONTAL);
        scrollRow.setGravity(Gravity.CENTER_VERTICAL);
        LinearLayout.LayoutParams scrollRowLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        scrollRowLp.topMargin = dp(6);
        panel.addView(scrollRow, scrollRowLp);

        TextView scrollLabel = new TextView(this);
        scrollLabel.setText("滚轮速度");
        scrollLabel.setTextColor(COLOR_MUTED);
        scrollLabel.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f);
        scrollRow.addView(scrollLabel, new LinearLayout.LayoutParams(dp(64), LinearLayout.LayoutParams.WRAP_CONTENT));

        SeekBar scrollSeek = new SeekBar(this);
        scrollSeek.setMax(25); // 0.5 .. 3.0 step 0.1
        scrollSeek.setProgress(Math.round((trackpadController.getScrollSensitivity() - 0.5f) * 10f));
        scrollRow.addView(scrollSeek, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1.0f));

        scrollValueView = new TextView(this);
        scrollValueView.setText(String.format("%.1fx", trackpadController.getScrollSensitivity()));
        scrollValueView.setTextColor(COLOR_TEXT);
        scrollValueView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f);
        scrollValueView.setGravity(Gravity.END);
        scrollRow.addView(scrollValueView, new LinearLayout.LayoutParams(dp(40), LinearLayout.LayoutParams.WRAP_CONTENT));

        scrollSeek.setOnSeekBarChangeListener(new SeekBar.OnSeekBarChangeListener() {
            @Override
            public void onProgressChanged(SeekBar seekBar, int progress, boolean fromUser) {
                float val = 0.5f + progress * 0.1f;
                trackpadController.setScrollSensitivity(val);
                scrollValueView.setText(String.format("%.1fx", val));
                savePrefs();
            }
            @Override public void onStartTrackingTouch(SeekBar seekBar) {}
            @Override public void onStopTrackingTouch(SeekBar seekBar) {}
        });

        // Toggles + Switch to Video Stream
        LinearLayout toggleRow = new LinearLayout(this);
        toggleRow.setOrientation(LinearLayout.HORIZONTAL);
        LinearLayout.LayoutParams toggleRowLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        toggleRowLp.topMargin = dp(10);
        panel.addView(toggleRow, toggleRowLp);

        naturalScrollBtn = makeSmallToggle(
                trackpadController.isNaturalScroll() ? "自然滚动" : "传统滚动",
                trackpadController.isNaturalScroll());
        naturalScrollBtn.setOnClickListener(v -> {
            boolean next = !trackpadController.isNaturalScroll();
            trackpadController.setNaturalScroll(next);
            naturalScrollBtn.setText(next ? "自然滚动" : "传统滚动");
            styleSmallToggle(naturalScrollBtn, next);
            savePrefs();
        });
        toggleRow.addView(naturalScrollBtn, new LinearLayout.LayoutParams(0, dp(36), 1.0f));

        hapticBtn = makeSmallToggle(hapticEnabled ? "触感反馈开" : "触感反馈关", hapticEnabled);
        hapticBtn.setOnClickListener(v -> {
            hapticEnabled = !hapticEnabled;
            hapticBtn.setText(hapticEnabled ? "触感反馈开" : "触感反馈关");
            styleSmallToggle(hapticBtn, hapticEnabled);
            savePrefs();
        });
        LinearLayout.LayoutParams hapLp = new LinearLayout.LayoutParams(0, dp(36), 1.0f);
        hapLp.leftMargin = dp(8);
        toggleRow.addView(hapticBtn, hapLp);

        Button switchVideoBtn = makeSmallToggle("切换画面串流", false);
        switchVideoBtn.setOnClickListener(v -> switchToFullVideoViewer());
        LinearLayout.LayoutParams vidLp = new LinearLayout.LayoutParams(0, dp(36), 1.05f);
        vidLp.leftMargin = dp(8);
        toggleRow.addView(switchVideoBtn, vidLp);

        return panel;
    }

    private LinearLayout buildMouseButtonsRow() {
        LinearLayout row = new LinearLayout(this);
        row.setOrientation(LinearLayout.HORIZONTAL);
        row.setBackgroundColor(COLOR_BG);
        row.setPadding(dp(12), 0, dp(12), dp(8));

        Button leftBtn = makeMouseButton("左键", RelativeTrackpadController.BUTTON_LEFT);
        Button midBtn = makeMouseButton("中键", RelativeTrackpadController.BUTTON_MIDDLE);
        Button rightBtn = makeMouseButton("右键", RelativeTrackpadController.BUTTON_RIGHT);

        row.addView(leftBtn, new LinearLayout.LayoutParams(0, dp(50), 5.0f));
        LinearLayout.LayoutParams midLp = new LinearLayout.LayoutParams(0, dp(50), 2.2f);
        midLp.leftMargin = dp(8);
        row.addView(midBtn, midLp);
        LinearLayout.LayoutParams rightLp = new LinearLayout.LayoutParams(0, dp(50), 5.0f);
        rightLp.leftMargin = dp(8);
        row.addView(rightBtn, rightLp);

        return row;
    }

    private Button makeMouseButton(String label, int buttonCode) {
        Button b = new Button(this);
        b.setAllCaps(false);
        b.setText(label);
        b.setTextColor(COLOR_TEXT);
        b.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13.5f);
        b.setTypeface(null, Typeface.BOLD);
        b.setMinHeight(0);
        b.setMinimumHeight(0);
        b.setMinWidth(0);
        b.setMinimumWidth(0);
        b.setBackground(roundedDrawable(COLOR_CARD, COLOR_BORDER, dp(14)));
        b.setOnTouchListener((v, ev) -> {
            int action = ev.getActionMasked();
            if (action == MotionEvent.ACTION_DOWN) {
                b.setBackground(roundedDrawable(COLOR_ACCENT, 0xFF60A5FA, dp(14)));
                if (hapticEnabled) {
                    b.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP);
                }
                long h = viewerHandle;
                if (h != 0) {
                    NativeBridge.viewerSendButton(h, buttonCode, true);
                }
                return true;
            } else if (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL) {
                b.setBackground(roundedDrawable(COLOR_CARD, COLOR_BORDER, dp(14)));
                long h = viewerHandle;
                if (h != 0) {
                    NativeBridge.viewerSendButton(h, buttonCode, false);
                }
                return true;
            }
            return false;
        });
        return b;
    }

    private HorizontalScrollView buildShortcutKeyBar() {
        HorizontalScrollView scroll = new HorizontalScrollView(this);
        scroll.setHorizontalScrollBarEnabled(false);
        scroll.setBackgroundColor(0xFF0A101D);
        scroll.setPadding(dp(10), dp(6), dp(10), dp(6));

        LinearLayout row = new LinearLayout(this);
        row.setOrientation(LinearLayout.HORIZONTAL);
        row.setGravity(Gravity.CENTER_VERTICAL);
        scroll.addView(row);

        ctrlModBtn = addModifierKey(row, "Ctrl", ScanCodeMap.CTRL_LEFT);
        altModBtn = addModifierKey(row, "Alt", ScanCodeMap.ALT_LEFT);
        shiftModBtn = addModifierKey(row, "Shift", ScanCodeMap.SHIFT_LEFT);
        winModBtn = addModifierKey(row, "Win", ScanCodeMap.META_LEFT);

        addTapKey(row, "Esc", 0x0001);
        addTapKey(row, "Tab", 0x000f);
        addTapKey(row, "Enter", 0x001c);
        addTapKey(row, "⌫", 0x000e);
        addComboKey(row, "复制", ScanCodeMap.CTRL_LEFT, 0x002e);      // Ctrl+C
        addComboKey(row, "粘贴", ScanCodeMap.CTRL_LEFT, 0x002f);      // Ctrl+V
        addComboKey(row, "撤销", ScanCodeMap.CTRL_LEFT, 0x002c);      // Ctrl+Z
        addComboKey(row, "全选", ScanCodeMap.CTRL_LEFT, 0x001e);      // Ctrl+A
        addComboKey(row, "切窗", ScanCodeMap.ALT_LEFT, 0x000f);       // Alt+Tab
        addComboKey(row, "保存", ScanCodeMap.CTRL_LEFT, 0x001f);      // Ctrl+S
        addTapKey(row, "↑", 0xe048);
        addTapKey(row, "↓", 0xe050);
        addTapKey(row, "←", 0xe04b);
        addTapKey(row, "→", 0xe04d);
        addTapKey(row, "Del", 0xe053);
        addTapKey(row, "Home", 0xe047);
        addTapKey(row, "End", 0xe04f);
        addTapKey(row, "PgUp", 0xe049);
        addTapKey(row, "PgDn", 0xe051);
        addTapKey(row, "F5", 0x003f);
        addTapKey(row, "F11", 0x0057);

        return scroll;
    }

    private LinearLayout buildVirtualKeypadPanel() {
        LinearLayout panel = new LinearLayout(this);
        panel.setOrientation(LinearLayout.VERTICAL);
        panel.setBackgroundColor(0xFF0B1220);
        panel.setPadding(dp(12), dp(8), dp(12), dp(6));

        // Row 1: F1..F6
        LinearLayout fRow1 = new LinearLayout(this);
        fRow1.setOrientation(LinearLayout.HORIZONTAL);
        panel.addView(fRow1);
        int[] f1Scans = {0x003b, 0x003c, 0x003d, 0x003e, 0x003f, 0x0040};
        for (int i = 0; i < f1Scans.length; i++) {
            addGridKey(fRow1, "F" + (i + 1), f1Scans[i], null, i > 0);
        }

        // Row 2: F7..F12
        LinearLayout fRow2 = new LinearLayout(this);
        fRow2.setOrientation(LinearLayout.HORIZONTAL);
        LinearLayout.LayoutParams r2Lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        r2Lp.topMargin = dp(6);
        panel.addView(fRow2, r2Lp);
        int[] f2Scans = {0x0041, 0x0042, 0x0043, 0x0044, 0x0057, 0x0058};
        for (int i = 0; i < f2Scans.length; i++) {
            addGridKey(fRow2, "F" + (i + 7), f2Scans[i], null, i > 0);
        }

        // Row 3: Navigation + System shortcuts
        LinearLayout navRow1 = new LinearLayout(this);
        navRow1.setOrientation(LinearLayout.HORIZONTAL);
        LinearLayout.LayoutParams n1Lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        n1Lp.topMargin = dp(6);
        panel.addView(navRow1, n1Lp);
        addGridKey(navRow1, "Home", 0xe047, null, false);
        addGridKey(navRow1, "PgUp", 0xe049, null, true);
        addGridKey(navRow1, "↑", 0xe048, null, true);
        addGridKey(navRow1, "PgDn", 0xe051, null, true);
        addGridKey(navRow1, "桌面", 0, () -> sendComboTap(ScanCodeMap.META_LEFT, 0x0020), true); // Win+D

        // Row 4: Left / Down / Right / End / Lock
        LinearLayout navRow2 = new LinearLayout(this);
        navRow2.setOrientation(LinearLayout.HORIZONTAL);
        LinearLayout.LayoutParams n2Lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        n2Lp.topMargin = dp(6);
        panel.addView(navRow2, n2Lp);
        addGridKey(navRow2, "End", 0xe04f, null, false);
        addGridKey(navRow2, "←", 0xe04b, null, true);
        addGridKey(navRow2, "↓", 0xe050, null, true);
        addGridKey(navRow2, "→", 0xe04d, null, true);
        addGridKey(navRow2, "关窗", 0, () -> sendComboTap(ScanCodeMap.ALT_LEFT, 0x003e), true); // Alt+F4

        return panel;
    }

    private void addGridKey(LinearLayout row, String label, int scanCode, Runnable customAction, boolean withMargin) {
        Button b = new Button(this);
        b.setAllCaps(false);
        b.setText(label);
        b.setTextColor(COLOR_TEXT);
        b.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        b.setTypeface(null, Typeface.BOLD);
        b.setMinWidth(0);
        b.setMinimumWidth(0);
        b.setMinHeight(0);
        b.setMinimumHeight(0);
        b.setPadding(dp(2), 0, dp(2), 0);
        b.setBackground(roundedDrawable(COLOR_CARD, COLOR_BORDER, dp(10)));
        b.setOnClickListener(v -> {
            if (hapticEnabled) {
                b.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP);
            }
            if (customAction != null) {
                customAction.run();
            } else if (scanCode != 0) {
                sendRemoteKeyTap(scanCode);
            }
        });
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(0, dp(36), 1.0f);
        if (withMargin) {
            lp.leftMargin = dp(6);
        }
        row.addView(b, lp);
    }

    private LinearLayout buildBottomDock() {
        LinearLayout dock = new LinearLayout(this);
        dock.setOrientation(LinearLayout.HORIZONTAL);
        dock.setBackgroundColor(COLOR_SURFACE);
        dock.setPadding(dp(12), dp(8), dp(12), dp(10));

        Button imeBtn = new Button(this);
        imeBtn.setAllCaps(false);
        imeBtn.setText("⌨  键盘输入");
        imeBtn.setTextColor(Color.WHITE);
        imeBtn.setTextSize(TypedValue.COMPLEX_UNIT_SP, 14);
        imeBtn.setTypeface(null, Typeface.BOLD);
        imeBtn.setMinHeight(0);
        imeBtn.setMinimumHeight(0);
        imeBtn.setBackground(roundedDrawable(COLOR_ACCENT, 0xFF60A5FA, dp(14)));
        imeBtn.setOnClickListener(v -> toggleSystemKeyboard());
        dock.addView(imeBtn, new LinearLayout.LayoutParams(0, dp(44), 1.55f));

        fnPadToggleBtn = new Button(this);
        fnPadToggleBtn.setAllCaps(false);
        fnPadToggleBtn.setText("方向/Fn");
        fnPadToggleBtn.setTextColor(COLOR_TEXT);
        fnPadToggleBtn.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13);
        fnPadToggleBtn.setTypeface(null, Typeface.BOLD);
        fnPadToggleBtn.setMinHeight(0);
        fnPadToggleBtn.setMinimumHeight(0);
        fnPadToggleBtn.setBackground(roundedDrawable(COLOR_CARD, COLOR_BORDER, dp(14)));
        fnPadToggleBtn.setOnClickListener(v -> toggleFnPadPanel());
        LinearLayout.LayoutParams fnLp = new LinearLayout.LayoutParams(0, dp(44), 1.0f);
        fnLp.leftMargin = dp(8);
        dock.addView(fnPadToggleBtn, fnLp);

        Button pasteBtn = new Button(this);
        pasteBtn.setAllCaps(false);
        pasteBtn.setText("粘贴剪贴板");
        pasteBtn.setTextColor(COLOR_TEXT);
        pasteBtn.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13);
        pasteBtn.setTypeface(null, Typeface.BOLD);
        pasteBtn.setMinHeight(0);
        pasteBtn.setMinimumHeight(0);
        pasteBtn.setBackground(roundedDrawable(COLOR_CARD, COLOR_BORDER, dp(14)));
        pasteBtn.setOnClickListener(v -> pasteLocalClipboardToRemote());
        LinearLayout.LayoutParams pasteLp = new LinearLayout.LayoutParams(0, dp(44), 1.05f);
        pasteLp.leftMargin = dp(8);
        dock.addView(pasteBtn, pasteLp);

        return dock;
    }

    private Button addModifierKey(LinearLayout row, String label, int scanCode) {
        Button b = makeKeyBarButton(label);
        b.setOnClickListener(v -> {
            if (hapticEnabled) {
                b.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP);
            }
            cycleModifier(scanCode);
        });
        row.addView(b);
        return b;
    }

    private void addTapKey(LinearLayout row, String label, int scanCode) {
        Button b = makeKeyBarButton(label);
        b.setOnClickListener(v -> {
            if (hapticEnabled) {
                b.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP);
            }
            sendRemoteKeyTap(scanCode);
        });
        row.addView(b);
    }

    private void addComboKey(LinearLayout row, String label, int modScan, int keyScan) {
        Button b = makeKeyBarButton(label);
        b.setOnClickListener(v -> {
            if (hapticEnabled) {
                b.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP);
            }
            sendComboTap(modScan, keyScan);
        });
        row.addView(b);
    }

    private Button makeKeyBarButton(String label) {
        Button b = new Button(this);
        b.setAllCaps(false);
        b.setText(label);
        b.setTextColor(COLOR_TEXT);
        b.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        b.setTypeface(null, Typeface.BOLD);
        b.setMinWidth(0);
        b.setMinimumWidth(0);
        b.setMinHeight(0);
        b.setMinimumHeight(0);
        b.setPadding(dp(12), 0, dp(12), 0);
        b.setBackground(roundedDrawable(COLOR_CARD, COLOR_BORDER, dp(10)));
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT, dp(34));
        lp.rightMargin = dp(6);
        b.setLayoutParams(lp);
        return b;
    }

    private void cycleModifier(int scanCode) {
        long h = viewerHandle;
        int cur = getModState(scanCode);
        int next = (cur + 1) % 3;
        setModState(scanCode, next);
        if (h != 0) {
            if (cur == MOD_OFF && next != MOD_OFF) {
                NativeBridge.viewerSendKey(h, scanCode, true);
            } else if (cur != MOD_OFF && next == MOD_OFF) {
                NativeBridge.viewerSendKey(h, scanCode, false);
            }
        }
        refreshModifierUi();
    }

    private int getModState(int scanCode) {
        if (scanCode == ScanCodeMap.CTRL_LEFT) return modCtrl;
        if (scanCode == ScanCodeMap.ALT_LEFT) return modAlt;
        if (scanCode == ScanCodeMap.SHIFT_LEFT) return modShift;
        if (scanCode == ScanCodeMap.META_LEFT) return modWin;
        return MOD_OFF;
    }

    private void setModState(int scanCode, int state) {
        if (scanCode == ScanCodeMap.CTRL_LEFT) modCtrl = state;
        else if (scanCode == ScanCodeMap.ALT_LEFT) modAlt = state;
        else if (scanCode == ScanCodeMap.SHIFT_LEFT) modShift = state;
        else if (scanCode == ScanCodeMap.META_LEFT) modWin = state;
    }

    private void releaseOnceModifiers() {
        long h = viewerHandle;
        boolean changed = false;
        if (modCtrl == MOD_ONCE) {
            modCtrl = MOD_OFF;
            if (h != 0) NativeBridge.viewerSendKey(h, ScanCodeMap.CTRL_LEFT, false);
            changed = true;
        }
        if (modAlt == MOD_ONCE) {
            modAlt = MOD_OFF;
            if (h != 0) NativeBridge.viewerSendKey(h, ScanCodeMap.ALT_LEFT, false);
            changed = true;
        }
        if (modShift == MOD_ONCE) {
            modShift = MOD_OFF;
            if (h != 0) NativeBridge.viewerSendKey(h, ScanCodeMap.SHIFT_LEFT, false);
            changed = true;
        }
        if (modWin == MOD_ONCE) {
            modWin = MOD_OFF;
            if (h != 0) NativeBridge.viewerSendKey(h, ScanCodeMap.META_LEFT, false);
            changed = true;
        }
        if (changed) {
            refreshModifierUi();
        }
    }

    private void resetAllModifiersUi() {
        modCtrl = MOD_OFF;
        modAlt = MOD_OFF;
        modShift = MOD_OFF;
        modWin = MOD_OFF;
        refreshModifierUi();
    }

    private void refreshModifierUi() {
        styleModifierButton(ctrlModBtn, modCtrl, "Ctrl");
        styleModifierButton(altModBtn, modAlt, "Alt");
        styleModifierButton(shiftModBtn, modShift, "Shift");
        styleModifierButton(winModBtn, modWin, "Win");
    }

    private void styleModifierButton(Button b, int state, String baseLabel) {
        if (b == null) return;
        if (state == MOD_LOCKED) {
            b.setText(baseLabel + "·锁");
            b.setBackground(roundedDrawable(0xFFD97706, 0xFFFBBF24, dp(10)));
        } else if (state == MOD_ONCE) {
            b.setText(baseLabel);
            b.setBackground(roundedDrawable(COLOR_ACCENT, 0xFF60A5FA, dp(10)));
        } else {
            b.setText(baseLabel);
            b.setBackground(roundedDrawable(COLOR_CARD, COLOR_BORDER, dp(10)));
        }
    }

    private void sendRemoteKeyTap(int scanCode) {
        long h = viewerHandle;
        if (h == 0) return;
        NativeBridge.viewerSendKey(h, scanCode, true);
        NativeBridge.viewerSendKey(h, scanCode, false);
        releaseOnceModifiers();
    }

    private void sendComboTap(int modScan, int keyScan) {
        long h = viewerHandle;
        if (h == 0) return;
        boolean needPressMod = getModState(modScan) == MOD_OFF;
        if (needPressMod) {
            NativeBridge.viewerSendKey(h, modScan, true);
        }
        NativeBridge.viewerSendKey(h, keyScan, true);
        NativeBridge.viewerSendKey(h, keyScan, false);
        if (needPressMod) {
            NativeBridge.viewerSendKey(h, modScan, false);
        }
        releaseOnceModifiers();
    }

    private void toggleSystemKeyboard() {
        if (imeView == null) return;
        imeView.requestFocus();
        InputMethodManager imm = (InputMethodManager) getSystemService(Context.INPUT_METHOD_SERVICE);
        if (imm != null) {
            imm.toggleSoftInput(InputMethodManager.SHOW_FORCED, 0);
        }
    }

    private void toggleSettingsPanel() {
        settingsVisible = !settingsVisible;
        if (settingsPanel != null) {
            settingsPanel.setVisibility(settingsVisible ? View.VISIBLE : View.GONE);
        }
        if (settingsToggleBtn != null) {
            styleHeaderChip(settingsToggleBtn, settingsVisible, false);
        }
    }

    private void toggleFnPadPanel() {
        fnPadVisible = !fnPadVisible;
        if (fnPadPanel != null) {
            fnPadPanel.setVisibility(fnPadVisible ? View.VISIBLE : View.GONE);
        }
        if (fnPadToggleBtn != null) {
            fnPadToggleBtn.setBackground(roundedDrawable(
                    fnPadVisible ? COLOR_ACCENT_SOFT : COLOR_CARD,
                    fnPadVisible ? 0xFF60A5FA : COLOR_BORDER,
                    dp(14)));
        }
    }

    private void switchToFullVideoViewer() {
        String addr = targetAddr;
        String name = targetName;
        String plat = targetPlatform;
        String link = linkLabel;
        viewerHandle = 0;
        ViewerForegroundService.setUiListener(null);
        Intent it = new Intent(this, ViewerActivity.class);
        it.putExtra(ViewerActivity.EXTRA_ADDR, addr);
        it.putExtra(ViewerActivity.EXTRA_FPS, 60);
        it.putExtra(ViewerActivity.EXTRA_BITRATE, 10_000_000);
        it.putExtra(ViewerActivity.EXTRA_AUDIO, true);
        it.putExtra(ViewerActivity.EXTRA_VMODE, 0);
        it.putExtra(ViewerActivity.EXTRA_AUTO_RES, false);
        if (!name.isEmpty()) it.putExtra(ViewerActivity.EXTRA_TARGET_NAME, name);
        if (!plat.isEmpty()) it.putExtra(ViewerActivity.EXTRA_TARGET_PLATFORM, plat);
        if (!link.isEmpty()) it.putExtra(ViewerActivity.EXTRA_LINK_LABEL, link);
        startActivity(it);
        finish();
    }

    private void savePrefs() {
        getSharedPreferences(PREFS_NAME, MODE_PRIVATE)
                .edit()
                .putFloat(PREF_SENSITIVITY, trackpadController.getSensitivity())
                .putFloat(PREF_SCROLL_SENSITIVITY, trackpadController.getScrollSensitivity())
                .putBoolean(PREF_NATURAL_SCROLL, trackpadController.isNaturalScroll())
                .putBoolean(PREF_HAPTIC, hapticEnabled)
                .apply();
    }

    private void registerClipboardListener() {
        try {
            clipboardManager = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
            if (clipboardManager != null) {
                clipListener = () -> pushLocalClipboardNow(false);
                clipboardManager.addPrimaryClipChangedListener(clipListener);
            }
        } catch (Throwable ignored) {
        }
    }

    private void pushLocalClipboardNow(boolean notifyUser) {
        long h = viewerHandle;
        if (h == 0 || clipboardManager == null) {
            return;
        }
        try {
            ClipData clip = clipboardManager.getPrimaryClip();
            if (clip == null || clip.getItemCount() == 0) {
                return;
            }
            CharSequence cs = clip.getItemAt(0).coerceToText(this);
            String txt = cs != null ? cs.toString() : "";
            if (txt.isEmpty()) {
                return;
            }
            if (!notifyUser && txt.equals(lastClipboardSynced)) {
                return;
            }
            lastClipboardSynced = txt;
            NativeBridge.viewerOfferClipboard(h, txt);
            if (notifyUser) {
                Toast.makeText(this, "已同步剪贴板到电脑", Toast.LENGTH_SHORT).show();
            }
        } catch (Throwable ignored) {
        }
    }

    private void pasteLocalClipboardToRemote() {
        long h = viewerHandle;
        if (h == 0 || clipboardManager == null) {
            Toast.makeText(this, "尚未连接到电脑", Toast.LENGTH_SHORT).show();
            return;
        }
        try {
            ClipData clip = clipboardManager.getPrimaryClip();
            if (clip == null || clip.getItemCount() == 0) {
                Toast.makeText(this, "手机剪贴板为空", Toast.LENGTH_SHORT).show();
                return;
            }
            CharSequence cs = clip.getItemAt(0).coerceToText(this);
            String txt = cs != null ? cs.toString() : "";
            if (txt.isEmpty()) {
                Toast.makeText(this, "手机剪贴板为空", Toast.LENGTH_SHORT).show();
                return;
            }
            lastClipboardSynced = txt;
            NativeBridge.viewerPasteText(h, txt);
            if (hapticEnabled && rootColumn != null) {
                rootColumn.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP);
            }
            Toast.makeText(this, "已粘贴到电脑光标处", Toast.LENGTH_SHORT).show();
        } catch (Throwable ignored) {
        }
    }

    private void applyRemoteClipboardIfAny(long h) {
        String txt = NativeBridge.viewerTakeClipboard(h);
        if (txt == null || txt.isEmpty() || txt.equals(lastClipboardSynced) || clipboardManager == null) {
            return;
        }
        lastClipboardSynced = txt;
        try {
            clipboardManager.setPrimaryClip(ClipData.newPlainText("MoraLink", txt));
        } catch (Throwable ignored) {
        }
    }

    private void updateHeaderTexts(String sub, int dotColor) {
        if (titleView != null) {
            String desiredTitle = targetName.isEmpty() ? targetAddr : targetName;
            if (!desiredTitle.contentEquals(titleView.getText())) {
                titleView.setText(desiredTitle);
            }
        }
        if (statusSubView != null && !sub.equals(lastHeaderSub)) {
            lastHeaderSub = sub;
            statusSubView.setText(sub);
        }
        if (statusDot != null && dotColor != lastHeaderDotColor) {
            lastHeaderDotColor = dotColor;
            statusDot.setBackground(circleDrawable(dotColor));
        }
    }

    @Override
    public void onSessionReady(long handle) {
        uiHandler.post(() -> {
            if (!uiAlive) return;
            viewerHandle = handle;
            String suffix = linkLabel.isEmpty() ? "" : (" · " + linkLabel);
            updateHeaderTexts("纯键鼠已连接（无画面）" + suffix, 0xFF10B981);
            pushLocalClipboardNow(false);
        });
    }

    @Override
    public void onSessionFailed(String error) {
        uiHandler.post(() -> {
            if (!uiAlive) return;
            Toast.makeText(this, "连接失败：" + error, Toast.LENGTH_LONG).show();
            finish();
        });
    }

    @Override
    public void onSessionEnded() {
        uiHandler.post(() -> {
            if (!uiAlive) return;
            viewerHandle = 0;
            Toast.makeText(this, "无线键鼠连接已断开", Toast.LENGTH_SHORT).show();
            finish();
        });
    }

    private final Runnable hudUpdater = new Runnable() {
        @Override
        public void run() {
            if (!uiAlive) return;
            long h = viewerHandle;
            if (h != 0) {
                long[] s = new long[13];
                if (NativeBridge.viewerStats(h, s)) {
                    boolean ended = s[10] != 0;
                    if (ended) {
                        onSessionEnded();
                        return;
                    }
                    long rtt = s[9];
                    String rttStr = rtt >= 0 ? (rtt + "ms") : "--";
                    String suffix = linkLabel.isEmpty() ? "" : (" · " + linkLabel);
                    int dotColor = rtt < 0
                            ? 0xFFF59E0B
                            : (rtt <= 45 ? 0xFF10B981 : (rtt <= 110 ? 0xFF38BDF8 : 0xFFF59E0B));
                    updateHeaderTexts("无画面 · 纯键鼠 · " + rttStr + suffix, dotColor);
                    if (s[12] != 0) {
                        applyRemoteClipboardIfAny(h);
                    }
                }
            }
            uiHandler.postDelayed(this, 450);
        }
    };

    private void disconnectAndExit() {
        long h = viewerHandle;
        viewerHandle = 0;
        if (trackpadController != null) {
            trackpadController.cancelAll();
        } else if (h != 0) {
            NativeBridge.viewerSendReset(h);
        }
        resetAllModifiersUi();
        ViewerForegroundService.disconnect(this);
        finish();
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
            if (scan != ScanCodeMap.CTRL_LEFT
                    && scan != ScanCodeMap.ALT_LEFT
                    && scan != ScanCodeMap.SHIFT_LEFT
                    && scan != ScanCodeMap.META_LEFT) {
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
        if (settingsVisible) {
            toggleSettingsPanel();
            return;
        }
        if (fnPadVisible) {
            toggleFnPadPanel();
            return;
        }
        long now = System.currentTimeMillis();
        if (now - lastBackPressMs < 1800) {
            disconnectAndExit();
            return;
        }
        lastBackPressMs = now;
        Toast.makeText(this, "再按一次断开并退出无线键鼠", Toast.LENGTH_SHORT).show();
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus) {
            pushLocalClipboardNow(false);
        }
    }

    @Override
    protected void onPause() {
        super.onPause();
        if (trackpadController != null) {
            trackpadController.cancelAll();
        } else if (viewerHandle != 0) {
            NativeBridge.viewerSendReset(viewerHandle);
        }
        resetAllModifiersUi();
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
            try {
                clipboardManager.removePrimaryClipChangedListener(clipListener);
            } catch (Throwable ignored) {}
            clipListener = null;
        }
        super.onDestroy();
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
        NativeBridge.viewerPasteText(h, text.toString());
    }

    private void sendAsciiChar(char ch) {
        long h = viewerHandle;
        if (h == 0) return;
        int[] mapped = ScanCodeMap.fromUnicodeChar(ch);
        if (mapped == null) return;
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

    private Button makeHeaderChip(String text, boolean danger) {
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
        b.setPadding(dp(12), 0, dp(12), 0);
        styleHeaderChip(b, false, danger);
        return b;
    }

    private void styleHeaderChip(Button b, boolean active, boolean danger) {
        if (danger) {
            b.setBackground(roundedDrawable(0xFFDC2626, 0xFFEF4444, dp(12)));
        } else if (active) {
            b.setBackground(roundedDrawable(COLOR_ACCENT, 0xFF60A5FA, dp(12)));
        } else {
            b.setBackground(roundedDrawable(COLOR_CARD, COLOR_BORDER, dp(12)));
        }
    }

    private Button makeSmallToggle(String label, boolean active) {
        Button b = new Button(this);
        b.setAllCaps(false);
        b.setText(label);
        b.setTextColor(COLOR_TEXT);
        b.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        b.setTypeface(null, Typeface.BOLD);
        b.setMinWidth(0);
        b.setMinimumWidth(0);
        b.setMinHeight(0);
        b.setMinimumHeight(0);
        b.setPadding(dp(8), 0, dp(8), 0);
        styleSmallToggle(b, active);
        return b;
    }

    private void styleSmallToggle(Button b, boolean active) {
        b.setBackground(roundedDrawable(
                active ? COLOR_ACCENT_SOFT : COLOR_CARD,
                active ? 0xFF60A5FA : COLOR_BORDER,
                dp(10)));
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

    private int dp(int v) {
        return Math.round(v * getResources().getDisplayMetrics().density);
    }

    /** Subtle fingertip glow feedback on the screenless trackpad surface. */
    private final class TouchVisualOverlay extends View {
        private final Paint ringPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint corePaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final float[] px = new float[3];
        private final float[] py = new float[3];
        private int activeCount = 0;
        private long lastMoveDrawMs = 0;

        TouchVisualOverlay(Context context) {
            super(context);
            ringPaint.setStyle(Paint.Style.STROKE);
            ringPaint.setStrokeWidth(dp(2));
            ringPaint.setColor(0x663B82F6);
            corePaint.setStyle(Paint.Style.FILL);
            corePaint.setColor(0x3360A5FA);
        }

        void updateMotion(MotionEvent ev) {
            int action = ev.getActionMasked();
            if (action == MotionEvent.ACTION_MOVE) {
                long now = android.os.SystemClock.uptimeMillis();
                if (now - lastMoveDrawMs < 16) {
                    return;
                }
                lastMoveDrawMs = now;
            }
            if (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL) {
                activeCount = 0;
            } else {
                int count = Math.min(3, ev.getPointerCount());
                int upIdx = action == MotionEvent.ACTION_POINTER_UP ? ev.getActionIndex() : -1;
                int out = 0;
                for (int i = 0; i < count; i++) {
                    if (i == upIdx) continue;
                    px[out] = ev.getX(i);
                    py[out] = ev.getY(i);
                    out++;
                }
                activeCount = out;
            }
            postInvalidateOnAnimation();
        }

        @Override
        protected void onDraw(Canvas canvas) {
            super.onDraw(canvas);
            float r = dp(24);
            for (int i = 0; i < activeCount; i++) {
                canvas.drawCircle(px[i], py[i], r, corePaint);
                canvas.drawCircle(px[i], py[i], r, ringPaint);
            }
        }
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
