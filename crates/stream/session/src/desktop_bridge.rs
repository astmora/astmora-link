//! Shared desktop control bridge coordinating live human streaming (`stream-host`)
//! and AI/RPC remote actions (`astmora-node-core`).
//!
//! Platform-independent core:
//! - [`InputArbiter`]: Human-priority control lock preventing human/Agent input fights.
//! - [`FrameTap`]: Demand-driven single-frame handoff from a running 60fps stream
//!   with single-atomic-load idle overhead.
//! - [`SharedDesktopHub`]: Process-wide (or test-isolated) state shared between stream host and node actions.
//! - Coordinate conversion & key-chord scan-code mapping shared across platforms.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

/// Default window after human stream input during which Agent GUI/input actions pause.
pub const DEFAULT_HUMAN_HOLD_WINDOW: Duration = Duration::from_millis(2500);
pub const MAX_HUMAN_HOLD_WINDOW: Duration = Duration::from_secs(60);

/// Physical/virtual display rectangle in virtual desktop pixel coordinates.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayGeometry {
    pub name: String,
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
    pub is_virtual: bool,
}

/// Display-local rectangle aligned 1:1 with `screen.capture` pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub width: i32,
    pub height: i32,
}

impl LocalRect {
    pub fn center(self) -> (i32, i32) {
        (self.left + self.width / 2, self.top + self.height / 2)
    }

    pub fn is_empty(self) -> bool {
        self.width <= 0 || self.height <= 0
    }
}

impl DisplayGeometry {
    pub fn right(&self) -> i32 {
        self.left.saturating_add(self.width as i32)
    }

    pub fn bottom(&self) -> i32 {
        self.top.saturating_add(self.height as i32)
    }

    pub fn contains_point(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right() && y >= self.top && y < self.bottom()
    }

    /// Maps display-local pixel coordinates `(x, y)` into `0..=65535` normalized coordinates
    /// accepted by `wire::input::InputEvent::Pointer`.
    pub fn local_to_normalized(&self, x: i32, y: i32) -> (u16, u16) {
        let max_x = i64::from(self.width.saturating_sub(1)).max(1);
        let max_y = i64::from(self.height.saturating_sub(1)).max(1);
        let cx = i64::from(x).clamp(0, max_x);
        let cy = i64::from(y).clamp(0, max_y);
        let nx = if self.width <= 1 {
            0
        } else {
            ((cx * 65535 + max_x / 2) / max_x).clamp(0, 65535) as u16
        };
        let ny = if self.height <= 1 {
            0
        } else {
            ((cy * 65535 + max_y / 2) / max_y).clamp(0, 65535) as u16
        };
        (nx, ny)
    }

    /// Maps virtual desktop absolute pixel coordinates `(vx, vy)` to normalized `0..=65535`
    /// coordinates relative to this display.
    pub fn screen_point_to_normalized(&self, vx: i32, vy: i32) -> (u16, u16) {
        self.local_to_normalized(vx.saturating_sub(self.left), vy.saturating_sub(self.top))
    }

    /// Converts a virtual-desktop bounding rectangle into display-local coordinates
    /// clamped to `[0, width]` x `[0, height]`.
    pub fn screen_rect_to_local(&self, left: i32, top: i32, right: i32, bottom: i32) -> LocalRect {
        let w = self.width as i32;
        let h = self.height as i32;
        let l = left.saturating_sub(self.left).clamp(0, w);
        let t = top.saturating_sub(self.top).clamp(0, h);
        let r = right.saturating_sub(self.left).clamp(l, w);
        let b = bottom.saturating_sub(self.top).clamp(t, h);
        LocalRect {
            left: l,
            top: t,
            right: r,
            bottom: b,
            width: r - l,
            height: b - t,
        }
    }
}

/// Raw top-down BGRA frame delivered from a live streaming capture or on-demand capture.
#[derive(Clone, Debug)]
pub struct CapturedBgraFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    pub display: DisplayGeometry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlOwner {
    Idle,
    Human,
    Agent,
    PausedByHuman,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlStatus {
    pub owner: ControlOwner,
    pub human_takeover: bool,
    pub stream_active: bool,
    pub active_display: Option<String>,
    pub agent_display: Option<String>,
    pub virtual_displays: Vec<String>,
    pub human_hold_ms: u64,
    pub human_idle_ms: Option<u64>,
    pub pause_reason: Option<String>,
    pub takeover_count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentBlocked {
    HumanTakeover { reason: Option<String> },
    HumanRecentlyActive { remaining_ms: u64 },
}

impl fmt::Display for AgentBlocked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HumanTakeover { reason: Some(r) } if !r.is_empty() => {
                write!(f, "paused_by_human: 人工已接管桌面控制（{r}）")
            }
            Self::HumanTakeover { .. } => {
                write!(f, "paused_by_human: 人工已接管桌面控制，请等待交回 Agent 后继续")
            }
            Self::HumanRecentlyActive { remaining_ms } => write!(
                f,
                "paused_by_human: 检测到串流人工操作，Agent 输入已自动避让（约 {remaining_ms}ms 后恢复）"
            ),
        }
    }
}

struct ArbiterInner {
    owner: ControlOwner,
    human_takeover: bool,
    pause_reason: Option<String>,
    last_human_input: Option<Instant>,
    last_agent_input: Option<Instant>,
    human_hold_window: Duration,
    takeover_count: u64,
}

impl Default for ArbiterInner {
    fn default() -> Self {
        Self {
            owner: ControlOwner::Idle,
            human_takeover: false,
            pause_reason: None,
            last_human_input: None,
            last_agent_input: None,
            human_hold_window: DEFAULT_HUMAN_HOLD_WINDOW,
            takeover_count: 0,
        }
    }
}

/// Human-priority input arbiter shared between stream ingress and Agent RPC actions.
pub struct InputArbiter {
    inner: Mutex<ArbiterInner>,
}

impl Default for InputArbiter {
    fn default() -> Self {
        Self::new()
    }
}

impl InputArbiter {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(ArbiterInner::default()),
        }
    }

    /// Records a human input event from the streaming session.
    /// Returns `true` if the Agent previously held control and its held keys/buttons
    /// should be released immediately before injecting the human event.
    pub fn on_human_input(&self) -> bool {
        self.on_human_input_at(Instant::now())
    }

    pub fn on_human_input_at(&self, now: Instant) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let preempted_agent = g.owner == ControlOwner::Agent;
        if preempted_agent {
            g.takeover_count = g.takeover_count.saturating_add(1);
        }
        g.last_human_input = Some(now);
        g.owner = if g.human_takeover {
            ControlOwner::PausedByHuman
        } else {
            ControlOwner::Human
        };
        preempted_agent
    }

    /// Explicitly locks control for the human operator until [`resume_agent`] is called.
    /// Returns `true` if the Agent was active and inputs should be released.
    pub fn set_human_takeover(&self, reason: Option<String>) -> bool {
        self.set_human_takeover_at(Instant::now(), reason)
    }

    pub fn set_human_takeover_at(&self, now: Instant, reason: Option<String>) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let preempted_agent = g.owner == ControlOwner::Agent;
        if !g.human_takeover {
            g.takeover_count = g.takeover_count.saturating_add(1);
        }
        g.human_takeover = true;
        g.pause_reason = reason.filter(|s| !s.trim().is_empty());
        g.last_human_input = Some(now);
        g.owner = ControlOwner::PausedByHuman;
        preempted_agent
    }

    /// Hands control back to the Agent, clearing both sticky takeover and recent-human hold.
    pub fn resume_agent(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.human_takeover = false;
        g.pause_reason = None;
        g.last_human_input = None;
        g.owner = ControlOwner::Idle;
    }

    /// Tunes the passive human-priority window (clamped to `0..=60s`).
    pub fn set_hold_window(&self, window: Duration) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.human_hold_window = window.min(MAX_HUMAN_HOLD_WINDOW);
    }

    /// Checks whether an Agent input/UI mutation may proceed right now.
    pub fn try_acquire_agent(&self, force: bool) -> Result<(), AgentBlocked> {
        self.try_acquire_agent_at(Instant::now(), force)
    }

    pub fn try_acquire_agent_at(&self, now: Instant, force: bool) -> Result<(), AgentBlocked> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !force {
            if g.human_takeover {
                g.owner = ControlOwner::PausedByHuman;
                return Err(AgentBlocked::HumanTakeover {
                    reason: g.pause_reason.clone(),
                });
            }
            if let Some(last_human) = g.last_human_input {
                let elapsed = now.saturating_duration_since(last_human);
                if elapsed < g.human_hold_window {
                    let remaining_ms = g
                        .human_hold_window
                        .saturating_sub(elapsed)
                        .as_millis()
                        .max(1) as u64;
                    g.owner = ControlOwner::Human;
                    return Err(AgentBlocked::HumanRecentlyActive { remaining_ms });
                }
            }
        }
        g.last_agent_input = Some(now);
        g.owner = ControlOwner::Agent;
        Ok(())
    }

    /// Marks the desktop idle if no sticky takeover is active (e.g., when stream disconnects).
    pub fn clear_transient_human(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !g.human_takeover && g.owner == ControlOwner::Human {
            g.owner = ControlOwner::Idle;
            g.last_human_input = None;
        }
    }

    pub fn snapshot_status(
        &self,
        now: Instant,
        stream_active: bool,
        active_display: Option<String>,
        agent_display: Option<String>,
        virtual_displays: Vec<String>,
    ) -> ControlStatus {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let human_idle_ms = g
            .last_human_input
            .map(|t| now.saturating_duration_since(t).as_millis() as u64);
        let effective_owner = if g.human_takeover {
            ControlOwner::PausedByHuman
        } else if g.owner == ControlOwner::Human
            && g.last_human_input
                .is_some_and(|t| now.saturating_duration_since(t) >= g.human_hold_window)
        {
            ControlOwner::Idle
        } else {
            g.owner
        };
        ControlStatus {
            owner: effective_owner,
            human_takeover: g.human_takeover,
            stream_active,
            active_display,
            agent_display,
            virtual_displays,
            human_hold_ms: g.human_hold_window.as_millis() as u64,
            human_idle_ms,
            pause_reason: g.pause_reason.clone(),
            takeover_count: g.takeover_count,
        }
    }
}

struct PendingFrameRequest {
    preferred_display: Option<String>,
    tx: mpsc::SyncSender<Result<CapturedBgraFrame, String>>,
    deadline: Instant,
}

/// Demand-driven single-frame tap from an active stream loop.
/// When no snapshot is requested, the hot loop only executes one `AtomicBool::load(Relaxed)`.
pub struct FrameTap {
    requested: AtomicBool,
    pending: Mutex<Option<PendingFrameRequest>>,
}

impl Default for FrameTap {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameTap {
    pub fn new() -> Self {
        Self {
            requested: AtomicBool::new(false),
            pending: Mutex::new(None),
        }
    }

    #[inline]
    pub fn has_request(&self) -> bool {
        self.requested.load(Ordering::Relaxed)
    }

    /// Registers a single-frame snapshot request to be fulfilled by the live stream loop.
    pub fn request(
        &self,
        preferred_display: Option<String>,
        timeout: Duration,
    ) -> mpsc::Receiver<Result<CapturedBgraFrame, String>> {
        let (tx, rx) = mpsc::sync_channel(1);
        let req = PendingFrameRequest {
            preferred_display: preferred_display.filter(|s| !s.trim().is_empty()),
            tx,
            deadline: Instant::now() + timeout,
        };
        let mut g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = g.replace(req) {
            let _ = prev.tx.try_send(Err("superseded by newer capture request".into()));
        }
        self.requested.store(true, Ordering::Release);
        rx
    }

    /// Checks whether the pending request matches `active_display` and is still fresh.
    /// If so, removes and returns the response sender so the stream thread can deliver one frame.
    pub fn take_if_matching(
        &self,
        active_display: Option<&str>,
    ) -> Option<mpsc::SyncSender<Result<CapturedBgraFrame, String>>> {
        if !self.requested.load(Ordering::Acquire) {
            return None;
        }
        let mut g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let Some(req) = g.as_ref() else {
            self.requested.store(false, Ordering::Release);
            return None;
        };
        if Instant::now() >= req.deadline {
            let _ = g.take();
            self.requested.store(false, Ordering::Release);
            return None;
        }
        if let Some(pref) = req.preferred_display.as_deref() {
            let matches = active_display.is_some_and(|act| act.eq_ignore_ascii_case(pref));
            if !matches {
                return None;
            }
        }
        let taken = g.take().map(|r| r.tx);
        self.requested.store(false, Ordering::Release);
        taken
    }

    /// Cancels any waiting snapshot caller (e.g., when a stream session ends) so it
    /// immediately falls back to on-demand capture.
    pub fn clear(&self) {
        let mut g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = g.take() {
            let _ = prev.tx.try_send(Err("stream session ended".into()));
        }
        self.requested.store(false, Ordering::Release);
    }

    /// Clears a timed-out pending request so the stream hot loop does not inspect stale state.
    pub fn cancel_if_expired(&self) {
        if !self.requested.load(Ordering::Acquire) {
            return;
        }
        let mut g = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if g.as_ref().is_none_or(|req| Instant::now() >= req.deadline) {
            let _ = g.take();
            self.requested.store(false, Ordering::Release);
        }
    }
}

/// Process-wide (or test-scoped) coordination hub between `stream-host` and `astmora-node-core`.
pub struct SharedDesktopHub {
    arbiter: InputArbiter,
    stream_active: AtomicBool,
    active_display: RwLock<Option<String>>,
    agent_display: RwLock<Option<String>>,
    virtual_displays: RwLock<Vec<String>>,
    frame_tap: FrameTap,
}

impl Default for SharedDesktopHub {
    fn default() -> Self {
        Self {
            arbiter: InputArbiter::new(),
            stream_active: AtomicBool::new(false),
            active_display: RwLock::new(None),
            agent_display: RwLock::new(None),
            virtual_displays: RwLock::new(Vec::new()),
            frame_tap: FrameTap::new(),
        }
    }
}

static GLOBAL_DESKTOP_HUB: OnceLock<Arc<SharedDesktopHub>> = OnceLock::new();

impl SharedDesktopHub {
    pub fn global() -> &'static Arc<Self> {
        GLOBAL_DESKTOP_HUB.get_or_init(|| Arc::new(Self::default()))
    }

    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn arbiter(&self) -> &InputArbiter {
        &self.arbiter
    }

    pub fn frame_tap(&self) -> &FrameTap {
        &self.frame_tap
    }

    pub fn is_stream_active(&self) -> bool {
        self.stream_active.load(Ordering::Acquire)
    }

    pub fn set_stream_active(&self, active: bool, active_display: Option<String>) {
        self.stream_active.store(active, Ordering::Release);
        *self.active_display.write().unwrap_or_else(|e| e.into_inner()) = active_display;
        if !active {
            self.frame_tap.clear();
            self.arbiter.clear_transient_human();
        }
    }

    pub fn set_active_display(&self, display: Option<String>) {
        *self.active_display.write().unwrap_or_else(|e| e.into_inner()) =
            display.filter(|s| !s.trim().is_empty());
    }

    pub fn active_display(&self) -> Option<String> {
        self.active_display
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_agent_display(&self, display: Option<String>) {
        *self.agent_display.write().unwrap_or_else(|e| e.into_inner()) =
            display.filter(|s| !s.trim().is_empty());
    }

    pub fn agent_display(&self) -> Option<String> {
        self.agent_display
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_virtual_displays(&self, displays: Vec<String>) {
        *self
            .virtual_displays
            .write()
            .unwrap_or_else(|e| e.into_inner()) = displays;
    }

    pub fn virtual_displays(&self) -> Vec<String> {
        self.virtual_displays
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Resolves the preferred display name for an Agent action:
    /// explicit parameter (`@virtual` resolves to the first active virtual display)
    /// -> pinned `agent_display` -> live streaming `active_display`.
    pub fn resolve_target_display(&self, explicit: Option<&str>) -> Option<String> {
        let resolve_special = |raw: &str| -> Option<String> {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
                return None;
            }
            if trimmed.eq_ignore_ascii_case("virtual") || trimmed.eq_ignore_ascii_case("@virtual") {
                return self.virtual_displays().into_iter().next();
            }
            Some(trimmed.to_string())
        };
        if let Some(exp) = explicit {
            if let Some(resolved) = resolve_special(exp) {
                return Some(resolved);
            }
        }
        if let Some(pinned) = self.agent_display() {
            if let Some(resolved) = resolve_special(&pinned) {
                return Some(resolved);
            }
        }
        self.active_display()
    }

    pub fn status(&self) -> ControlStatus {
        self.arbiter.snapshot_status(
            Instant::now(),
            self.is_stream_active(),
            self.active_display(),
            self.agent_display(),
            self.virtual_displays(),
        )
    }
}

/// Parsed keyboard chord expressed in IBM Set-1 scan codes (extended keys have `0xE0` high byte).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyChord {
    pub modifiers: Vec<u16>,
    pub key: u16,
}

/// Maps a single human-readable key token (e.g. `"Return"`, `"ctrl"`, `"F5"`, `"a"`)
/// to its IBM Set-1 scan code used by Windows `SendInput(KEYEVENTF_SCANCODE)` and `wire::input`.
pub fn key_name_to_set1_scancode(name: &str) -> Option<u16> {
    let token = name.trim();
    if token.is_empty() {
        return None;
    }
    let lower = token.to_ascii_lowercase();
    let code = match lower.as_str() {
        "escape" | "esc" => 0x0001,
        "1" | "!" => 0x0002,
        "2" | "@" => 0x0003,
        "3" | "#" => 0x0004,
        "4" | "$" => 0x0005,
        "5" | "%" => 0x0006,
        "6" | "^" => 0x0007,
        "7" | "&" => 0x0008,
        "8" | "*" => 0x0009,
        "9" | "(" => 0x000a,
        "0" | ")" => 0x000b,
        "-" | "_" | "minus" => 0x000c,
        "=" | "+" | "equal" | "equals" => 0x000d,
        "backspace" | "bs" | "back" => 0x000e,
        "tab" => 0x000f,
        "q" => 0x0010,
        "w" => 0x0011,
        "e" => 0x0012,
        "r" => 0x0013,
        "t" => 0x0014,
        "y" => 0x0015,
        "u" => 0x0016,
        "i" => 0x0017,
        "o" => 0x0018,
        "p" => 0x0019,
        "[" | "{" | "bracketleft" => 0x001a,
        "]" | "}" | "bracketright" => 0x001b,
        "return" | "enter" | "ret" => 0x001c,
        "ctrl" | "control" | "lctrl" | "control_l" => 0x001d,
        "rctrl" | "control_r" => 0xe01d,
        "a" => 0x001e,
        "s" => 0x001f,
        "d" => 0x0020,
        "f" => 0x0021,
        "g" => 0x0022,
        "h" => 0x0023,
        "j" => 0x0024,
        "k" => 0x0025,
        "l" => 0x0026,
        ";" | ":" | "semicolon" => 0x0027,
        "'" | "\"" | "apostrophe" | "quote" => 0x0028,
        "`" | "~" | "grave" | "backtick" => 0x0029,
        "shift" | "lshift" | "shift_l" => 0x002a,
        "\\" | "|" | "backslash" => 0x002b,
        "z" => 0x002c,
        "x" => 0x002d,
        "c" => 0x002e,
        "v" => 0x002f,
        "b" => 0x0030,
        "n" => 0x0031,
        "m" => 0x0032,
        "," | "<" | "comma" => 0x0033,
        "." | ">" | "period" => 0x0034,
        "/" | "?" | "slash" => 0x0035,
        "rshift" | "shift_r" => 0x0036,
        "alt" | "lalt" | "alt_l" => 0x0038,
        "ralt" | "alt_r" | "altgr" => 0xe038,
        "space" | " " => 0x0039,
        "capslock" | "caps_lock" | "caps" => 0x003a,
        "f1" => 0x003b,
        "f2" => 0x003c,
        "f3" => 0x003d,
        "f4" => 0x003e,
        "f5" => 0x003f,
        "f6" => 0x0040,
        "f7" => 0x0041,
        "f8" => 0x0042,
        "f9" => 0x0043,
        "f10" => 0x0044,
        "f11" => 0x0057,
        "f12" => 0x0058,
        "printscreen" | "prtsc" | "sysrq" => 0xe037,
        "home" => 0xe047,
        "up" | "arrowup" => 0xe048,
        "pageup" | "page_up" | "pgup" | "prior" => 0xe049,
        "left" | "arrowleft" => 0xe04b,
        "right" | "arrowright" => 0xe04d,
        "end" => 0xe04f,
        "down" | "arrowdown" => 0xe050,
        "pagedown" | "page_down" | "pgdn" | "next" => 0xe051,
        "insert" | "ins" => 0xe052,
        "delete" | "del" => 0xe053,
        "win" | "super" | "meta" | "cmd" | "lwin" | "super_l" => 0xe05b,
        "rwin" | "super_r" => 0xe05c,
        "menu" | "apps" | "contextmenu" => 0xe05d,
        _ => return None,
    };
    Some(code)
}

fn is_modifier_scancode(code: u16) -> bool {
    matches!(
        code,
        0x001d | 0xe01d | 0x002a | 0x0036 | 0x0038 | 0xe038 | 0xe05b | 0xe05c
    )
}

/// Parses a single key or chord expression such as `"Return"`, `"ctrl+c"`, `"ctrl+shift+s"`,
/// `"alt+f4"`, or `"win+r"` into IBM Set-1 scan codes.
pub fn parse_key_chord(raw: &str) -> Result<KeyChord, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err("unsupported key".into());
    }
    if trimmed == "+" {
        return Ok(KeyChord {
            modifiers: vec![0x002a],
            key: 0x000d,
        });
    }
    let parts: Vec<&str> = trimmed
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() || parts.len() > 5 {
        return Err(format!("unsupported key '{trimmed}'"));
    }
    let mut codes = Vec::with_capacity(parts.len());
    for part in parts {
        let code =
            key_name_to_set1_scancode(part).ok_or_else(|| format!("unsupported key '{part}'"))?;
        codes.push(code);
    }
    if codes.len() == 1 {
        return Ok(KeyChord {
            modifiers: Vec::new(),
            key: codes[0],
        });
    }
    let key = codes.pop().unwrap();
    for &m in &codes {
        if !is_modifier_scancode(m) {
            return Err(format!("unsupported modifier in key chord '{trimmed}'"));
        }
    }
    Ok(KeyChord {
        modifiers: codes,
        key,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arbiter_prioritizes_human_and_releases_agent_after_hold_window() {
        let arbiter = InputArbiter::new();
        arbiter.set_hold_window(Duration::from_millis(1000));
        let t0 = Instant::now();

        assert!(arbiter.try_acquire_agent_at(t0, false).is_ok());
        assert!(arbiter.on_human_input_at(t0 + Duration::from_millis(100)));
        assert!(!arbiter.on_human_input_at(t0 + Duration::from_millis(200)));

        let blocked = arbiter
            .try_acquire_agent_at(t0 + Duration::from_millis(500), false)
            .unwrap_err();
        match blocked {
            AgentBlocked::HumanRecentlyActive { remaining_ms } => {
                assert!(remaining_ms >= 690 && remaining_ms <= 710);
            }
            other => panic!("expected HumanRecentlyActive, got {other:?}"),
        }

        // Force bypasses passive hold, but normal call succeeds once window elapses.
        assert!(arbiter
            .try_acquire_agent_at(t0 + Duration::from_millis(1250), false)
            .is_ok());
    }

    #[test]
    fn sticky_human_takeover_blocks_until_explicit_resume() {
        let arbiter = InputArbiter::new();
        let t0 = Instant::now();

        assert!(arbiter.try_acquire_agent_at(t0, false).is_ok());
        assert!(arbiter.set_human_takeover_at(t0, Some("处理验证码".into())));

        let err = arbiter
            .try_acquire_agent_at(t0 + Duration::from_secs(600), false)
            .unwrap_err();
        assert!(err.to_string().starts_with("paused_by_human:"));
        assert!(err.to_string().contains("处理验证码"));

        arbiter.resume_agent();
        assert!(arbiter
            .try_acquire_agent_at(t0 + Duration::from_secs(601), false)
            .is_ok());
    }

    #[test]
    fn display_geometry_maps_multi_monitor_and_negative_offsets() {
        let left_monitor = DisplayGeometry {
            name: r"\\.\DISPLAY2".into(),
            left: -1920,
            top: 0,
            width: 1920,
            height: 1080,
            primary: false,
            is_virtual: true,
        };
        assert!(left_monitor.contains_point(-100, 500));
        assert!(!left_monitor.contains_point(0, 500));

        assert_eq!(left_monitor.local_to_normalized(0, 0), (0, 0));
        assert_eq!(left_monitor.local_to_normalized(1919, 1079), (65535, 65535));
        let (nx, ny) = left_monitor.screen_point_to_normalized(-960, 540);
        assert!((nx as i32 - 32768).abs() <= 40);
        assert!((ny as i32 - 32768).abs() <= 40);

        let local = left_monitor.screen_rect_to_local(-1820, 100, -1700, 140);
        assert_eq!(local.left, 100);
        assert_eq!(local.top, 100);
        assert_eq!(local.width, 120);
        assert_eq!(local.height, 40);
        assert_eq!(local.center(), (160, 120));
    }

    #[test]
    fn frame_tap_delivers_matching_frame_and_clears_on_stop() {
        let hub = SharedDesktopHub::new();
        hub.set_stream_active(true, Some(r"\\.\DISPLAY1".into()));
        assert!(!hub.frame_tap().has_request());

        let rx = hub
            .frame_tap()
            .request(Some(r"\\.\DISPLAY1".into()), Duration::from_secs(1));
        assert!(hub.frame_tap().has_request());
        assert!(hub
            .frame_tap()
            .take_if_matching(Some(r"\\.\DISPLAY2"))
            .is_none());
        let tx = hub
            .frame_tap()
            .take_if_matching(Some(r"\\.\display1"))
            .expect("case-insensitive display match");
        assert!(!hub.frame_tap().has_request());

        let frame = CapturedBgraFrame {
            width: 2,
            height: 2,
            bgra: vec![0; 16],
            display: DisplayGeometry {
                name: r"\\.\DISPLAY1".into(),
                left: 0,
                top: 0,
                width: 2,
                height: 2,
                primary: true,
                is_virtual: false,
            },
        };
        tx.send(Ok(frame)).unwrap();
        let got = rx.recv().unwrap().unwrap();
        assert_eq!((got.width, got.height), (2, 2));

        let rx2 = hub.frame_tap().request(None, Duration::from_secs(5));
        hub.set_stream_active(false, None);
        assert!(!hub.frame_tap().has_request());
        assert!(rx2.recv().unwrap().is_err());
    }

    #[test]
    fn key_chord_parser_handles_shortcuts_and_rejects_bad_input() {
        assert_eq!(
            parse_key_chord("Return").unwrap(),
            KeyChord {
                modifiers: vec![],
                key: 0x001c
            }
        );
        assert_eq!(
            parse_key_chord("ctrl+shift+s").unwrap(),
            KeyChord {
                modifiers: vec![0x001d, 0x002a],
                key: 0x001f
            }
        );
        assert_eq!(
            parse_key_chord("alt+F4").unwrap(),
            KeyChord {
                modifiers: vec![0x0038],
                key: 0x003e
            }
        );
        assert_eq!(
            parse_key_chord("win+r").unwrap(),
            KeyChord {
                modifiers: vec![0xe05b],
                key: 0x0013
            }
        );
        assert!(parse_key_chord("a+b").is_err());
        assert!(parse_key_chord("a;rm").is_err());
    }

    #[test]
    fn hub_resolves_virtual_and_pinned_displays() {
        let hub = SharedDesktopHub::new();
        hub.set_stream_active(true, Some(r"\\.\DISPLAY1".into()));
        hub.set_virtual_displays(vec![r"\\.\DISPLAY3".into()]);

        assert_eq!(
            hub.resolve_target_display(None).as_deref(),
            Some(r"\\.\DISPLAY1")
        );
        assert_eq!(
            hub.resolve_target_display(Some("@virtual")).as_deref(),
            Some(r"\\.\DISPLAY3")
        );
        hub.set_agent_display(Some("@virtual".into()));
        assert_eq!(
            hub.resolve_target_display(None).as_deref(),
            Some(r"\\.\DISPLAY3")
        );
        assert_eq!(
            hub.resolve_target_display(Some(r"\\.\DISPLAY2")).as_deref(),
            Some(r"\\.\DISPLAY2")
        );
    }

    #[test]
    fn screen_to_virtual_desktop_pointer_roundtrip_is_pixel_accurate() {
        let monitors = [
            DisplayGeometry {
                name: r"\\.\DISPLAY1".into(),
                left: 0,
                top: 0,
                width: 1920,
                height: 1080,
                primary: true,
                is_virtual: false,
            },
            DisplayGeometry {
                name: r"\\.\DISPLAY2".into(),
                left: 1920,
                top: 0,
                width: 2560,
                height: 1440,
                primary: false,
                is_virtual: true,
            },
            DisplayGeometry {
                name: r"\\.\DISPLAY3".into(),
                left: -1920,
                top: 0,
                width: 1920,
                height: 1080,
                primary: false,
                is_virtual: false,
            },
        ];
        // Combined virtual desktop: [-1920..4480) x [0..1440)
        let vdesk = (-1920, 0, 6400, 1440);
        for m in &monitors {
            let samples = [
                (m.left, m.top),
                (m.left + m.width as i32 / 2, m.top + m.height as i32 / 2),
                (m.left + m.width as i32 - 1, m.top + m.height as i32 - 1),
            ];
            for (vx, vy) in samples {
                let (nx, ny) = m.screen_point_to_normalized(vx, vy);
                let (abs_x, abs_y) = crate::control::map_pointer_to_virtual_desktop(
                    nx,
                    ny,
                    (m.left, m.top, m.width, m.height),
                    vdesk,
                );
                let landed_x = vdesk.0 + ((i64::from(abs_x) * i64::from(vdesk.2)) / 65536) as i32;
                let landed_y = vdesk.1 + ((i64::from(abs_y) * i64::from(vdesk.3)) / 65536) as i32;
                assert!(
                    (landed_x - vx).abs() <= 1 && (landed_y - vy).abs() <= 1,
                    "monitor {} target ({vx},{vy}) landed at ({landed_x},{landed_y})",
                    m.name
                );
            }
        }
    }
}
