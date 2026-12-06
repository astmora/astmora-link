import { display, promptAction, router, window } from '@kit.ArkUI';
import { common } from '@kit.AbilityKit';
import { pasteboard } from '@kit.BasicServicesKit';
import astmora, { ViewerConnectResult, ViewerStats } from 'libastmora_ohos.so';
import {
  ohosKeyCodeToScanCode,
  SCAN_C,
  SCAN_DELETE,
  SCAN_DOWN,
  SCAN_ENTER,
  SCAN_ESC,
  SCAN_LALT,
  SCAN_LCTRL,
  SCAN_LEFT,
  SCAN_LWIN,
  SCAN_RIGHT,
  SCAN_TAB,
  SCAN_UP,
  SCAN_V
} from '../common/ScanCodeMap';
import {
  ACTION_CANCEL,
  ACTION_DOWN,
  ACTION_MOVE,
  ACTION_POINTER_DOWN,
  ACTION_POINTER_UP,
  ACTION_UP,
  BUTTON_BACK,
  BUTTON_FORWARD,
  BUTTON_LEFT,
  BUTTON_MIDDLE,
  BUTTON_RIGHT,
  computeAutoResolution,
  MODE_DIRECT,
  MODE_GAME_RELATIVE,
  MODE_TRACKPAD,
  normalizedToContainer,
  TouchInputController,
  TouchInputSink,
  zoomedTouchToNormalized
} from '../common/TouchInputController';
import {
  computeViewportRect,
  FIT_CONTAIN,
  FIT_COVER,
  FIT_STRETCH,
  ViewerRouteParams
} from '../common/Types';

const SCAN_LSHIFT: number = 0x002a;
const SCAN_D: number = 0x0020;
const SCAN_F11: number = 0x0057;

const MOD_OFF: number = 0;
const MOD_ONCE: number = 1;
const MOD_LOCKED: number = 2;

interface ActiveTouchPt {
  x: number;
  y: number;
}

interface RemoteDisplayItem {
  name: string;
  width: number;
  height: number;
  active: boolean;
}

interface RemoteDisplaysPayload {
  active?: string;
  displays?: RemoteDisplayRaw[];
}

interface RemoteDisplayRaw {
  name?: string;
  width?: number;
  height?: number;
}

interface ResolutionOption {
  id: string;
  label: string;
  sub: string;
  width: number;
  height: number;
  autoFit: boolean;
}

@Entry
@Component
struct ViewerPage {
  @State targetAddr: string = '';
  @State targetTitle: string = '远端桌面';
  @State linkLabel: string = '';
  @State connected: boolean = false;
  @State connectError: string = '';
  @State audioEnabled: boolean = true;
  @State fitMode: number = FIT_CONTAIN;

  @State touchMode: number = MODE_DIRECT;
  @State oneShotRightClick: boolean = false;
  @State zoomScale: number = 1.0;
  @State zoomPanX: number = 0;
  @State zoomPanY: number = 0;
  @State cursorViewX: number = 0;
  @State cursorViewY: number = 0;

  @State toolbarExpanded: boolean = false;
  @State showKeyBar: boolean = false;
  @State showTextInput: boolean = false;
  @State showDisplayPicker: boolean = false;
  @State showResolutionPicker: boolean = false;
  @State remoteDisplays: RemoteDisplayItem[] = [];
  @State textDraft: string = '';

  @State modCtrl: number = MOD_OFF;
  @State modAlt: number = MOD_OFF;
  @State modShift: number = MOD_OFF;
  @State modWin: number = MOD_OFF;

  @State videoW: number = 1920;
  @State videoH: number = 1080;
  @State stageW: number = 1;
  @State stageH: number = 1;
  @State videoRectW: number = 1;
  @State videoRectH: number = 1;
  @State statsFps: number = 0;
  @State statsRttMs: number = -1;

  private reqFps: number = 60;
  private reqBitrateMbps: number = 14;
  private reqVirtualMode: number = 0;
  private reqAutoRes: boolean = false;
  private reqWidth: number = 0;
  private reqHeight: number = 0;
  private targetPlatform: string = '';
  private userManuallyPickedFit: boolean = false;
  private autoFilledBlackBars: boolean = false;
  @State resolutionOptions: ResolutionOption[] = [
    { id: 'local', label: '本地分辨率', sub: '使用本机原生屏幕分辨率', width: 0, height: 0, autoFit: false },
    { id: 'auto', label: '适配本机比例', sub: '按本机比例均衡缩放', width: 0, height: 0, autoFit: true },
    { id: '1920x1080', label: '1080P 高清', sub: '1920 × 1080 · 16:9 标准', width: 1920, height: 1080, autoFit: false },
    { id: '2560x1440', label: '2K 宽屏', sub: '2560 × 1440 · 16:9 细腻', width: 2560, height: 1440, autoFit: false },
    { id: '2560x1600', label: '2K 平板', sub: '2560 × 1600 · 16:10 大屏', width: 2560, height: 1600, autoFit: false },
    { id: '1280x720', label: '720P 流畅', sub: '1280 × 720 · 省流量弱网', width: 1280, height: 720, autoFit: false },
    { id: '3840x2160', label: '4K 超清', sub: '3840 × 2160 · 极致细节', width: 3840, height: 2160, autoFit: false },
  ];
  private statsTimer: number = -1;
  private lastDecodedCount: number = 0;
  private lastDecodedTs: number = 0;
  private lastBackPressMs: number = 0;
  private lastClipboardSynced: string = '';
  private landscapeLocked: boolean = true;
  private pageDisappeared: boolean = false;
  private connectSeq: number = 0;

  private touchController: TouchInputController | null = null;
  private activePointers: Map<number, ActiveTouchPt> = new Map<number, ActiveTouchPt>();

  aboutToAppear(): void {
    const rawParams = router.getParams() as ViewerRouteParams | undefined;
    if (rawParams && rawParams.addr) {
      this.targetAddr = rawParams.addr;
      this.targetTitle = rawParams.title || rawParams.addr;
      this.linkLabel = rawParams.linkLabel || '';
      this.reqFps = rawParams.fps > 0 ? rawParams.fps : 60;
      this.reqBitrateMbps = rawParams.bitrateMbps > 0 ? rawParams.bitrateMbps : 14;
      this.audioEnabled = rawParams.audioEnabled;
      this.reqVirtualMode = rawParams.virtualDisplayMode >= 0 ? rawParams.virtualDisplayMode : 0;
      this.reqAutoRes = rawParams.autoResolution === true;
      this.reqWidth = (rawParams.reqWidth && rawParams.reqWidth >= 640) ? rawParams.reqWidth : 0;
      this.reqHeight = (rawParams.reqHeight && rawParams.reqHeight >= 480) ? rawParams.reqHeight : 0;
      this.targetPlatform = (rawParams.targetPlatform || '').trim().toLowerCase();
      if (rawParams.fitMode === FIT_COVER || rawParams.fitMode === FIT_STRETCH) {
        this.fitMode = rawParams.fitMode;
        this.userManuallyPickedFit = true;
      } else {
        this.fitMode = FIT_CONTAIN;
      }
    }
    this.initResolutionOptions();
    this.initTouchController();
    this.setImmersiveAndKeepAwake(true);
    this.startConnection();
  }

  private initResolutionOptions(): void {
    let localW = 0;
    let localH = 0;
    let fitW = 0;
    let fitH = 0;
    try {
      const d = display.getDefaultDisplaySync();
      let longEdge = Math.max(d.width, d.height);
      let shortEdge = Math.min(d.width, d.height);
      if (longEdge >= 640 && shortEdge >= 480) {
        if (longEdge > 3840 || shortEdge > 2160) {
          const ratio = Math.min(3840 / longEdge, 2160 / shortEdge);
          longEdge = Math.round(longEdge * ratio);
          shortEdge = Math.round(shortEdge * ratio);
        }
        localW = Math.max(640, Math.min(3840, longEdge)) & ~1;
        localH = Math.max(480, Math.min(2160, shortEdge)) & ~1;
      }
      const autoSize = computeAutoResolution(Math.max(d.width, d.height), Math.min(d.width, d.height));
      if (autoSize !== null) {
        fitW = autoSize.width;
        fitH = autoSize.height;
      }
    } catch (_err) {
      // ignore
    }
    const opts: ResolutionOption[] = [];
    if (localW >= 640 && localH >= 480) {
      opts.push({
        id: 'local',
        label: '本地分辨率',
        sub: `${localW} × ${localH} · 本机原生像素`,
        width: localW,
        height: localH,
        autoFit: false,
      });
    }
    opts.push({
      id: 'auto',
      label: '适配本机比例',
      sub: (fitW > 0 && fitH > 0) ? `${fitW} × ${fitH} · 均衡省带宽` : '按本机比例自动匹配',
      width: fitW,
      height: fitH,
      autoFit: true,
    });
    opts.push({ id: '1920x1080', label: '1080P 高清', sub: '1920 × 1080 · 16:9 标准', width: 1920, height: 1080, autoFit: false });
    opts.push({ id: '2560x1440', label: '2K 宽屏', sub: '2560 × 1440 · 16:9 细腻', width: 2560, height: 1440, autoFit: false });
    opts.push({ id: '2560x1600', label: '2K 平板', sub: '2560 × 1600 · 16:10 大屏', width: 2560, height: 1600, autoFit: false });
    opts.push({ id: '1280x720', label: '720P 流畅', sub: '1280 × 720 · 省流量弱网', width: 1280, height: 720, autoFit: false });
    opts.push({ id: '3840x2160', label: '4K 超清', sub: '3840 × 2160 · 极致细节', width: 3840, height: 2160, autoFit: false });
    this.resolutionOptions = opts;
  }

  aboutToDisappear(): void {
    this.pageDisappeared = true;
    this.connectSeq += 1;
    this.stopStatsTimer();
    this.activePointers.clear();
    if (this.touchController !== null) {
      this.touchController.cancelAll();
    }
    this.releaseAllModifiers();
    try {
      astmora.viewerSendReset();
      astmora.viewerDisconnect();
    } catch (_err) {
      // ignore
    }
    this.restoreWindowState();
  }

  onBackPress(): boolean {
    if (this.showResolutionPicker) {
      this.showResolutionPicker = false;
      return true;
    }
    if (this.showDisplayPicker) {
      this.showDisplayPicker = false;
      return true;
    }
    if (this.showTextInput) {
      this.showTextInput = false;
      return true;
    }
    if (this.showKeyBar) {
      this.showKeyBar = false;
      return true;
    }
    if (this.toolbarExpanded) {
      this.toolbarExpanded = false;
      return true;
    }
    const now = Date.now();
    if (this.connected && (now - this.lastBackPressMs) > 1800) {
      this.lastBackPressMs = now;
      this.toast('再按一次返回将断开远控');
      return true;
    }
    return false;
  }

  private initTouchController(): void {
    const sink: TouchInputSink = {
      sendPointer: (normX: number, normY: number): void => {
        if (this.connected) {
          astmora.viewerSendPointer(normX, normY);
        }
      },
      sendRelativePointer: (dx: number, dy: number): void => {
        if (this.connected) {
          astmora.viewerSendRelativePointer(dx, dy);
        }
      },
      sendButton: (button: number, pressed: boolean): void => {
        if (this.connected) {
          astmora.viewerSendButton(button, pressed);
        }
      },
      sendWheel: (delta: number): void => {
        if (this.connected) {
          astmora.viewerSendWheel(delta);
        }
      },
      sendReset: (): void => {
        if (this.connected) {
          astmora.viewerSendReset();
        }
        this.resetAllModifiersUi();
      },
      onOneShotRightClickConsumed: (): void => {
        this.oneShotRightClick = false;
      },
      onViewportTransformChanged: (scale: number, panX: number, panY: number): void => {
        this.zoomScale = scale;
        this.zoomPanX = panX;
        this.zoomPanY = panY;
        this.syncVirtualCursorPos();
      },
      onVirtualCursorMoved: (_normX: number, _normY: number): void => {
        this.syncVirtualCursorPos();
      }
    };
    this.touchController = new TouchInputController(sink);
    this.touchController.setFitMode(this.fitMode);
  }

  private syncVirtualCursorPos(): void {
    if (this.touchController === null) {
      return;
    }
    const pt = normalizedToContainer(
      this.touchController.getCursorNormX(),
      this.touchController.getCursorNormY(),
      this.stageW,
      this.stageH,
      this.videoW,
      this.videoH,
      this.zoomScale,
      this.zoomPanX,
      this.zoomPanY,
      this.fitMode
    );
    this.cursorViewX = pt.x;
    this.cursorViewY = pt.y;
  }

  private recomputeVideoLayout(): void {
    if (this.touchController !== null) {
      this.touchController.setFitMode(this.fitMode);
    }
    const vp = computeViewportRect(this.stageW, this.stageH, this.videoW, this.videoH, this.fitMode);
    this.videoRectW = vp.width;
    this.videoRectH = vp.height;
    if (this.touchController !== null) {
      this.touchController.reclampZoom(this.stageW, this.stageH, this.videoW, this.videoH);
    }
    this.syncVirtualCursorPos();
  }

  private maybeAutoEliminateBlackBars(): void {
    if (
      !this.connected ||
      !this.reqAutoRes ||
      this.userManuallyPickedFit ||
      this.autoFilledBlackBars ||
      this.fitMode !== FIT_CONTAIN
    ) {
      return;
    }
    if (this.targetPlatform === 'android' || this.targetPlatform === 'harmonyos') {
      return;
    }
    if (this.stageW < 100 || this.stageH < 100 || this.videoW < 100 || this.videoH < 100) {
      return;
    }
    const stageAspect = this.stageW / this.stageH;
    const videoAspect = this.videoW / this.videoH;
    const relDiff = Math.abs(stageAspect / videoAspect - 1.0);
    if (relDiff > 0.05 && relDiff <= 0.45) {
      this.autoFilledBlackBars = true;
      this.fitMode = FIT_STRETCH;
      this.recomputeVideoLayout();
      this.toast(`对方屏幕为 ${this.videoW}×${this.videoH}，已自动铺满消除黑边`);
    }
  }

  private setImmersiveAndKeepAwake(enable: boolean): void {
    try {
      const ctx = getContext(this) as common.UIAbilityContext;
      window.getLastWindow(ctx).then((win: window.Window) => {
        try {
          win.setWindowBackgroundColor(enable ? '#000000' : '#0B0D12');
        } catch (_bgErr) {
          // ignore
        }
        win.setWindowLayoutFullScreen(enable).catch(() => {});
        win.setWindowKeepScreenOn(enable).catch(() => {});
        win.setWindowSystemBarEnable(enable ? [] : ['status', 'navigation']).catch(() => {});
        win.setSpecificSystemBarEnabled('navigationIndicator', !enable).catch(() => {});
      }).catch(() => {});
    } catch (_err) {
      // ignore
    }
  }

  private restoreWindowState(): void {
    try {
      const ctx = getContext(this) as common.UIAbilityContext;
      window.getLastWindow(ctx).then((win: window.Window) => {
        try {
          win.setWindowBackgroundColor('#0B0D12');
        } catch (_bgErr) {
          // ignore
        }
        win.setWindowLayoutFullScreen(false).catch(() => {});
        win.setWindowKeepScreenOn(false).catch(() => {});
        win.setWindowSystemBarEnable(['status', 'navigation']).catch(() => {});
        win.setSpecificSystemBarEnabled('navigationIndicator', true).catch(() => {});
        win.setPreferredOrientation(window.Orientation.UNSPECIFIED).catch(() => {});
      }).catch(() => {});
    } catch (_err) {
      // ignore
    }
  }

  private toggleOrientationManual(): void {
    this.landscapeLocked = !this.landscapeLocked;
    try {
      const ctx = getContext(this) as common.UIAbilityContext;
      window.getLastWindow(ctx).then((win: window.Window) => {
        win.setPreferredOrientation(
          this.landscapeLocked ? window.Orientation.LANDSCAPE : window.Orientation.PORTRAIT
        ).catch(() => {});
      }).catch(() => {});
      this.toast(this.landscapeLocked ? '已切换横屏' : '已切换竖屏');
    } catch (_err) {
      // ignore
    }
  }

  private setFitModeManual(mode: number): void {
    this.userManuallyPickedFit = true;
    this.fitMode = mode;
    this.recomputeVideoLayout();
    if (mode === FIT_COVER) {
      this.toast('裁边满屏（等比无黑边）');
    } else if (mode === FIT_STRETCH) {
      this.toast('铺满全屏（无黑边）');
    } else {
      this.toast('完整原比例');
    }
  }

  private cycleFitMode(): void {
    const next = (this.fitMode + 1) % 3;
    this.setFitModeManual(next);
  }

  private fitModeLabel(): string {
    if (this.fitMode === FIT_COVER) return '裁边';
    if (this.fitMode === FIT_STRETCH) return '铺满';
    return '原比例';
  }

  private startConnection(): void {
    if (this.targetAddr.length === 0) {
      this.connectError = '缺少远端目标地址';
      return;
    }
    this.connectError = '';
    const seq = this.connectSeq + 1;
    this.connectSeq = seq;

    let reqW = 0;
    let reqH = 0;
    if (this.reqWidth >= 640 && this.reqHeight >= 480) {
      reqW = this.reqWidth;
      reqH = this.reqHeight;
    } else if (this.reqAutoRes) {
      try {
        const d = display.getDefaultDisplaySync();
        const longEdge = Math.max(d.width, d.height);
        const shortEdge = Math.min(d.width, d.height);
        const autoSize = computeAutoResolution(longEdge, shortEdge);
        if (autoSize !== null) {
          reqW = autoSize.width;
          reqH = autoSize.height;
        }
      } catch (_err) {
        // ignore
      }
    }

    astmora.viewerConnect(
      this.targetAddr,
      this.reqFps,
      this.reqBitrateMbps * 1000000,
      8,
      this.audioEnabled,
      this.reqVirtualMode,
      reqW,
      reqH
    ).then((res: ViewerConnectResult) => {
      if (this.pageDisappeared || this.connectSeq !== seq) {
        return;
      }
      if (!res.ok) {
        this.connectError = res.error || '连接远端失败';
        return;
      }
      this.connected = true;
      this.lastDecodedCount = 0;
      this.lastDecodedTs = Date.now();
      this.startStatsTimer();
    }).catch((err: Error) => {
      if (this.pageDisappeared || this.connectSeq !== seq) {
        return;
      }
      this.connectError = `${err}` || '连接远端失败';
    });
  }

  private startStatsTimer(): void {
    this.stopStatsTimer();
    this.statsTimer = setInterval(() => {
      const st: ViewerStats = astmora.viewerGetStats();
      if (st.width > 0 && st.height > 0 && (st.width !== this.videoW || st.height !== this.videoH)) {
        this.videoW = st.width;
        this.videoH = st.height;
        this.recomputeVideoLayout();
      }
      if (st.decodedFrames > 0) {
        this.maybeAutoEliminateBlackBars();
      }
      this.statsRttMs = st.rttMs;

      const now = Date.now();
      const dt = now - this.lastDecodedTs;
      if (dt >= 500) {
        const df = Math.max(0, st.decodedFrames - this.lastDecodedCount);
        this.statsFps = Math.round((df * 1000) / dt);
        this.lastDecodedCount = st.decodedFrames;
        this.lastDecodedTs = now;
      }

      if (st.hasRemoteClipboard) {
        const text = astmora.viewerTakeClipboard();
        if (text && text.length > 0 && text !== this.lastClipboardSynced) {
          this.lastClipboardSynced = text;
          try {
            const data = pasteboard.createData(pasteboard.MIMETYPE_TEXT_PLAIN, text);
            pasteboard.getSystemPasteboard().setDataSync(data);
          } catch (_err) {
            // ignore
          }
        }
      }

      if (st.ended && this.connected) {
        this.connected = false;
        this.connectError = '远端连接已断开';
        this.stopStatsTimer();
      }
    }, 450);
  }

  private stopStatsTimer(): void {
    if (this.statsTimer >= 0) {
      clearInterval(this.statsTimer);
      this.statsTimer = -1;
    }
  }

  private toast(msg: string): void {
    try {
      promptAction.showToast({ message: msg, duration: 1500 });
    } catch (_err) {
      // ignore
    }
  }

  private extractFirstTwoPointers(): [number, number, number, number] {
    let idx = 0;
    let x0 = 0;
    let y0 = 0;
    let x1 = 0;
    let y1 = 0;
    this.activePointers.forEach((pt: ActiveTouchPt) => {
      if (idx === 0) {
        x0 = pt.x;
        y0 = pt.y;
        x1 = pt.x;
        y1 = pt.y;
      } else if (idx === 1) {
        x1 = pt.x;
        y1 = pt.y;
      }
      idx++;
    });
    return [x0, y0, x1, y1];
  }

  private handleStageTouch(ev: TouchEvent): void {
    if (!this.connected || this.touchController === null) {
      return;
    }

    if (ev.type === TouchType.Cancel) {
      this.activePointers.clear();
      this.touchController.onTouch(
        ACTION_CANCEL, 0, 0, 0, 0, 0, this.stageW, this.stageH, this.videoW, this.videoH
      );
      return;
    }

    if (ev.type === TouchType.Down) {
      for (let i = 0; i < ev.touches.length; i++) {
        const t = ev.touches[i];
        if (this.activePointers.has(t.id)) {
          this.activePointers.set(t.id, { x: t.x, y: t.y });
        }
      }
      for (let i = 0; i < ev.changedTouches.length; i++) {
        const ct = ev.changedTouches[i];
        this.activePointers.set(ct.id, { x: ct.x, y: ct.y });
      }
      const count = this.activePointers.size;
      if (count === 0) {
        return;
      }
      const pts = this.extractFirstTwoPointers();
      const action = count === 1 ? ACTION_DOWN : ACTION_POINTER_DOWN;
      this.touchController.onTouch(
        action, count, pts[0], pts[1], pts[2], pts[3],
        this.stageW, this.stageH, this.videoW, this.videoH
      );
      return;
    }

    if (ev.type === TouchType.Move) {
      if (this.activePointers.size === 0) {
        for (let i = 0; i < ev.touches.length; i++) {
          const t = ev.touches[i];
          this.activePointers.set(t.id, { x: t.x, y: t.y });
        }
      } else {
        for (let i = 0; i < ev.touches.length; i++) {
          const t = ev.touches[i];
          if (this.activePointers.has(t.id)) {
            this.activePointers.set(t.id, { x: t.x, y: t.y });
          }
        }
      }
      const count = this.activePointers.size;
      if (count === 0) {
        return;
      }
      const pts = this.extractFirstTwoPointers();
      this.touchController.onTouch(
        ACTION_MOVE, count, pts[0], pts[1], pts[2], pts[3],
        this.stageW, this.stageH, this.videoW, this.videoH
      );
      return;
    }

    if (ev.type === TouchType.Up) {
      for (let i = 0; i < ev.touches.length; i++) {
        const t = ev.touches[i];
        if (this.activePointers.has(t.id)) {
          this.activePointers.set(t.id, { x: t.x, y: t.y });
        }
      }
      for (let i = 0; i < ev.changedTouches.length; i++) {
        const ct = ev.changedTouches[i];
        this.activePointers.set(ct.id, { x: ct.x, y: ct.y });
      }

      const beforeCount = this.activePointers.size;
      const pts = this.extractFirstTwoPointers();

      for (let i = 0; i < ev.changedTouches.length; i++) {
        this.activePointers.delete(ev.changedTouches[i].id);
      }

      if (this.activePointers.size === 0) {
        this.touchController.onTouch(
          ACTION_UP, 1, pts[0], pts[1], pts[0], pts[1],
          this.stageW, this.stageH, this.videoW, this.videoH
        );
      } else {
        this.touchController.onTouch(
          ACTION_POINTER_UP, beforeCount, pts[0], pts[1], pts[2], pts[3],
          this.stageW, this.stageH, this.videoW, this.videoH
        );
      }
    }
  }

  private handleStageMouse(ev: MouseEvent): void {
    if (!this.connected) {
      return;
    }
    const norm = zoomedTouchToNormalized(
      ev.x, ev.y, this.stageW, this.stageH, this.videoW, this.videoH,
      this.zoomScale, this.zoomPanX, this.zoomPanY, this.fitMode
    );
    if (norm !== null) {
      astmora.viewerSendPointer(norm.x, norm.y);
    }

    let btn = 0;
    if (ev.button === MouseButton.Left) btn = BUTTON_LEFT;
    else if (ev.button === MouseButton.Right) btn = BUTTON_RIGHT;
    else if (ev.button === MouseButton.Middle) btn = BUTTON_MIDDLE;
    else if (ev.button === MouseButton.Back) btn = BUTTON_BACK;
    else if (ev.button === MouseButton.Forward) btn = BUTTON_FORWARD;

    if (btn > 0) {
      if (ev.action === MouseAction.Press) {
        astmora.viewerSendButton(btn, true);
      } else if (ev.action === MouseAction.Release) {
        astmora.viewerSendButton(btn, false);
      }
    }
  }

  private handleStageKey(ev: KeyEvent): void {
    if (!this.connected) {
      return;
    }
    const sc = ohosKeyCodeToScanCode(ev.keyCode);
    if (sc === 0) {
      return;
    }
    astmora.viewerSendKey(sc, ev.type === KeyType.Down);
  }

  private cycleTouchMode(): void {
    if (this.touchController === null) {
      return;
    }
    const next = (this.touchMode + 1) % 3;
    this.touchMode = next;
    this.touchController.setMode(next);
    if (next !== MODE_DIRECT) {
      this.touchController.resetZoom();
    }
    this.syncVirtualCursorPos();
    if (next === MODE_DIRECT) {
      this.toast('直触模式：点哪按哪 · 长按右键 · 双指捏合缩放/滚轮');
    } else if (next === MODE_TRACKPAD) {
      this.toast('触控板模式：单指移光标 · 双指轻触右键 · 双指滑动滚轮');
    } else {
      this.toast('游戏视角模式：滑动转视角 · 单指左键 · 双指右键');
    }
  }

  private touchModeLabel(): string {
    if (this.touchMode === MODE_TRACKPAD) return '触控板';
    if (this.touchMode === MODE_GAME_RELATIVE) return '游戏';
    return '直触';
  }

  private toggleOneShotRightClick(): void {
    if (this.touchController === null) {
      return;
    }
    const next = !this.oneShotRightClick;
    this.oneShotRightClick = next;
    this.touchController.setOneShotRightClick(next);
  }

  private requestFitResolution(): void {
    if (!this.connected) {
      return;
    }
    try {
      const d = display.getDefaultDisplaySync();
      const target = computeAutoResolution(d.width, d.height);
      if (target !== null) {
        const scalePct = Math.max(100, Math.min(350, Math.round((d.densityPixels || 2) * 100)));
        astmora.viewerRequestResolution(target.width, target.height, scalePct);
        this.toast(`已切换分辨率：${target.width}×${target.height}`);
      }
    } catch (_err) {
      this.toast('读取屏幕参数失败');
    }
  }

  private applyResolutionOption(opt: ResolutionOption): void {
    this.showResolutionPicker = false;
    if (!this.connected) {
      return;
    }
    if (opt.id === 'local' && opt.width >= 640 && opt.height >= 480) {
      this.reqAutoRes = true;
      this.userManuallyPickedFit = false;
      this.autoFilledBlackBars = false;
      let scalePct = 150;
      try {
        const d = display.getDefaultDisplaySync();
        scalePct = Math.max(100, Math.min(350, Math.round((d.densityPixels || 2) * 100)));
      } catch (_err) {
        // fallback 150
      }
      astmora.viewerRequestResolution(opt.width, opt.height, scalePct);
      this.toast(`已请求本地分辨率：${opt.width}×${opt.height}`);
      setTimeout(() => {
        if (!this.pageDisappeared) {
          this.maybeAutoEliminateBlackBars();
        }
      }, 1200);
      return;
    }
    if (opt.autoFit) {
      this.reqAutoRes = true;
      this.userManuallyPickedFit = false;
      this.autoFilledBlackBars = false;
      this.requestFitResolution();
      setTimeout(() => {
        if (!this.pageDisappeared) {
          this.maybeAutoEliminateBlackBars();
        }
      }, 1200);
      return;
    }
    let scalePct = 100;
    if (opt.width >= 3840) {
      scalePct = 175;
    } else if (opt.width >= 2560) {
      scalePct = 150;
    }
    astmora.viewerRequestResolution(opt.width, opt.height, scalePct);
    this.toast(`已切换分辨率：${opt.width}×${opt.height}`);
  }

  private openDisplaySwitcher(): void {
    if (!this.connected) {
      return;
    }
    const raw = astmora.viewerGetDisplaysJson();
    if (raw && raw.length > 0) {
      try {
        const obj = JSON.parse(raw) as RemoteDisplaysPayload;
        const active = typeof obj.active === 'string' ? obj.active : '';
        const list = obj.displays;
        if (Array.isArray(list) && list.length > 1) {
          const items: RemoteDisplayItem[] = [];
          for (let i = 0; i < list.length; i++) {
            const d = list[i];
            const name = typeof d.name === 'string' ? d.name : `Display ${i + 1}`;
            items.push({
              name: name,
              width: typeof d.width === 'number' ? d.width : 0,
              height: typeof d.height === 'number' ? d.height : 0,
              active: name.toLowerCase() === active.toLowerCase()
            });
          }
          this.remoteDisplays = items;
          this.showDisplayPicker = true;
          return;
        }
      } catch (_err) {
        // fallback below
      }
    }
    astmora.viewerSelectNextDisplay();
    this.toast('已请求切换远端显示器');
  }

  private cycleModState(cur: number, scanCode: number): number {
    const next = (cur + 1) % 3;
    if (next === MOD_ONCE) {
      if (this.connected) astmora.viewerSendKey(scanCode, true);
    } else if (next === MOD_OFF) {
      if (this.connected) astmora.viewerSendKey(scanCode, false);
    }
    return next;
  }

  private releaseOnceModifiers(): void {
    if (this.modCtrl === MOD_ONCE) {
      this.modCtrl = MOD_OFF;
      if (this.connected) astmora.viewerSendKey(SCAN_LCTRL, false);
    }
    if (this.modAlt === MOD_ONCE) {
      this.modAlt = MOD_OFF;
      if (this.connected) astmora.viewerSendKey(SCAN_LALT, false);
    }
    if (this.modShift === MOD_ONCE) {
      this.modShift = MOD_OFF;
      if (this.connected) astmora.viewerSendKey(SCAN_LSHIFT, false);
    }
    if (this.modWin === MOD_ONCE) {
      this.modWin = MOD_OFF;
      if (this.connected) astmora.viewerSendKey(SCAN_LWIN, false);
    }
  }

  private releaseAllModifiers(): void {
    if (this.modCtrl !== MOD_OFF) astmora.viewerSendKey(SCAN_LCTRL, false);
    if (this.modAlt !== MOD_OFF) astmora.viewerSendKey(SCAN_LALT, false);
    if (this.modShift !== MOD_OFF) astmora.viewerSendKey(SCAN_LSHIFT, false);
    if (this.modWin !== MOD_OFF) astmora.viewerSendKey(SCAN_LWIN, false);
    this.resetAllModifiersUi();
  }

  private resetAllModifiersUi(): void {
    this.modCtrl = MOD_OFF;
    this.modAlt = MOD_OFF;
    this.modShift = MOD_OFF;
    this.modWin = MOD_OFF;
  }

  private sendKeyTap(scanCode: number): void {
    if (!this.connected) return;
    astmora.viewerSendKey(scanCode, true);
    astmora.viewerSendKey(scanCode, false);
    this.releaseOnceModifiers();
  }

  private sendCombo(mods: number[], key: number): void {
    if (!this.connected) return;
    for (let i = 0; i < mods.length; i++) {
      astmora.viewerSendKey(mods[i], true);
    }
    astmora.viewerSendKey(key, true);
    astmora.viewerSendKey(key, false);
    for (let i = mods.length - 1; i >= 0; i--) {
      astmora.viewerSendKey(mods[i], false);
    }
    this.releaseOnceModifiers();
  }

  private syncLocalClipboardToRemote(): void {
    try {
      const data = pasteboard.getSystemPasteboard().getDataSync();
      const text = data.getPrimaryText();
      if (text && text.length > 0) {
        this.lastClipboardSynced = text;
        astmora.viewerOfferClipboard(text);
        this.toast('已推送剪贴板至远端');
      } else {
        this.toast('本机剪贴板为空');
      }
    } catch (_err) {
      this.toast('读取剪贴板失败');
    }
  }

  private sendTextDraft(): void {
    const clean = this.textDraft;
    if (clean.length === 0) {
      return;
    }
    astmora.viewerPasteText(clean);
    this.textDraft = '';
    this.toast('已发送文字至远端');
  }

  private modBgColor(state: number): string {
    if (state === MOD_ONCE) return '#0284C7';
    if (state === MOD_LOCKED) return '#059669';
    return '#1E293B';
  }

  @Builder
  ToolBtn(label: string, active: boolean, danger: boolean, onTap: () => void) {
    Text(label)
      .fontSize(12)
      .fontColor(danger ? '#FFFFFF' : (active ? '#0B1120' : '#F8FAFC'))
      .fontWeight((active || danger) ? FontWeight.Bold : FontWeight.Medium)
      .backgroundColor(danger ? '#DC2626' : (active ? '#38BDF8' : '#334155'))
      .padding({ left: 10, right: 10, top: 6, bottom: 6 })
      .borderRadius(14)
      .onClick(onTap)
  }

  @Builder
  KeyBarBtn(label: string, bgColor: string, onTap: () => void) {
    Text(label)
      .fontSize(12)
      .fontColor('#FFFFFF')
      .fontWeight(FontWeight.Medium)
      .backgroundColor(bgColor)
      .padding({ left: 10, right: 10, top: 6, bottom: 6 })
      .borderRadius(12)
      .onClick(onTap)
  }

  build() {
    Stack({ alignContent: Alignment.Center }) {
      // 1. 全屏原生硬件解码 XComponent Surface 与触控/实体键鼠输入层
      Stack({ alignContent: Alignment.Center }) {
        Stack({ alignContent: Alignment.Center }) {
          XComponent({
            id: 'moralink_video',
            type: XComponentType.SURFACE,
            libraryname: 'astmora_ohos'
          })
            .width('100%')
            .height('100%')
            .scale({ x: this.zoomScale, y: this.zoomScale, centerX: '50%', centerY: '50%' })
            .hitTestBehavior(HitTestMode.None)
        }
        .width(this.videoRectW)
        .height(this.videoRectH)
        .translate({ x: this.zoomPanX, y: this.zoomPanY })
        .hitTestBehavior(HitTestMode.None)
      }
      .width('100%')
      .height('100%')
      .backgroundColor('#000000')
      .expandSafeArea([SafeAreaType.SYSTEM], [SafeAreaEdge.TOP, SafeAreaEdge.BOTTOM])
      .clip(true)
      .focusable(true)
      .defaultFocus(true)
      .onAreaChange((_oldVal: Area, newVal: Area) => {
        const nw = Number(newVal.width) || 1;
        const nh = Number(newVal.height) || 1;
        if (nw !== this.stageW || nh !== this.stageH) {
          this.stageW = nw;
          this.stageH = nh;
          this.recomputeVideoLayout();
        }
      })
      .onTouch((ev: TouchEvent) => this.handleStageTouch(ev))
      .onMouse((ev: MouseEvent) => this.handleStageMouse(ev))
      .onKeyEvent((ev: KeyEvent) => this.handleStageKey(ev))

      // 2. 触控板虚拟光标叠加层
      if (this.connected && this.touchMode === MODE_TRACKPAD) {
        Stack() {
          Circle({ width: 18, height: 18 })
            .fill('#4438BDF8')
            .stroke('#F8FAFC')
            .strokeWidth(2)
          Circle({ width: 5, height: 5 })
            .fill('#38BDF8')
        }
        .position({ x: this.cursorViewX - 9, y: this.cursorViewY - 9 })
        .hitTestBehavior(HitTestMode.None)
      }

      // 3. 右上角可折叠悬浮工具栏
      Row({ space: 6 }) {
        if (this.toolbarExpanded) {
          Scroll() {
            Row({ space: 6 }) {
              Text(`${this.targetTitle}${this.linkLabel.length > 0 ? ` · ${this.linkLabel}` : ''} · ${this.videoW}×${this.videoH} · ${this.statsFps} FPS · ${this.statsRttMs >= 0 ? `${this.statsRttMs}ms` : '--'}`)
                .fontSize(11)
                .fontColor('#E2E8F0')
                .padding({ left: 4, right: 4 })

              this.ToolBtn(this.touchModeLabel(), this.touchMode !== MODE_DIRECT, false, () => {
                this.cycleTouchMode();
              })

              this.ToolBtn(this.fitModeLabel(), this.fitMode !== FIT_CONTAIN, false, () => {
                this.cycleFitMode();
              })

              if (this.zoomScale > 1.03) {
                this.ToolBtn('1:1', true, false, () => {
                  if (this.touchController !== null) {
                    this.touchController.resetZoom();
                  }
                })
              }

              this.ToolBtn('右键', this.oneShotRightClick, false, () => {
                this.toggleOneShotRightClick();
              })

              this.ToolBtn('输入', this.showTextInput, false, () => {
                this.showTextInput = !this.showTextInput;
              })

              this.ToolBtn('按键栏', this.showKeyBar, false, () => {
                this.showKeyBar = !this.showKeyBar;
              })

              this.ToolBtn('切屏', this.showDisplayPicker, false, () => {
                this.showResolutionPicker = false;
                this.openDisplaySwitcher();
              })

              this.ToolBtn('分辨率', this.showResolutionPicker, false, () => {
                this.showDisplayPicker = false;
                this.showResolutionPicker = !this.showResolutionPicker;
              })

              this.ToolBtn('剪贴板', false, false, () => {
                this.syncLocalClipboardToRemote();
              })

              this.ToolBtn('旋转', false, false, () => {
                this.toggleOrientationManual();
              })

              this.ToolBtn(this.audioEnabled ? '声音' : '静音', !this.audioEnabled, false, () => {
                this.audioEnabled = !this.audioEnabled;
                astmora.viewerSetAudioEnabled(this.audioEnabled);
              })

              this.ToolBtn('刷新', false, false, () => {
                astmora.viewerRequestIdr();
              })

              this.ToolBtn('断开', false, true, () => {
                router.back();
              })
            }
            .padding({ left: 8, right: 8, top: 5, bottom: 5 })
          }
          .scrollable(ScrollDirection.Horizontal)
          .scrollBar(BarState.Off)
          .backgroundColor('#D8131B2E')
          .borderRadius(18)
          .constraintSize({ maxWidth: Math.max(180, this.stageW - 68) })
        }

        Text(this.toolbarExpanded ? '×' : `${this.statsFps > 0 ? `${this.statsFps} ` : ''}≡`)
          .fontSize(13)
          .fontColor('#FFFFFF')
          .fontWeight(FontWeight.Bold)
          .backgroundColor('#CC1E293B')
          .padding({ left: 12, right: 12, top: 7, bottom: 7 })
          .borderRadius(18)
          .onClick(() => {
            this.toolbarExpanded = !this.toolbarExpanded;
            if (!this.toolbarExpanded) {
              this.showDisplayPicker = false;
              this.showResolutionPicker = false;
            }
          })
      }
      .alignItems(VerticalAlign.Center)
      .position({ x: '100%', y: 10 })
      .markAnchor({ x: '100%', y: 0 })
      .padding({ right: 10, left: 10 })

      // 4. 底部文字输入 & 快捷键栏
      if (this.showTextInput || this.showKeyBar) {
        Column({ space: 8 }) {
          if (this.showTextInput) {
            Row({ space: 8 }) {
              TextInput({ placeholder: '输入中文或英文发送至远端焦点框…', text: this.textDraft })
                .layoutWeight(1)
                .height(38)
                .fontSize(13)
                .fontColor('#F8FAFC')
                .placeholderColor('#94A3B8')
                .backgroundColor('#E60F172A')
                .borderRadius(10)
                .padding({ left: 12, right: 12 })
                .onChange((v: string) => {
                  this.textDraft = v;
                })
                .onSubmit(() => this.sendTextDraft())
              this.ToolBtn('发送', true, false, () => this.sendTextDraft())
              this.ToolBtn('收起', false, false, () => {
                this.showTextInput = false;
              })
            }
            .padding({ left: 12, right: 12 })
            .width('100%')
          }

          if (this.showKeyBar) {
            Scroll() {
              Row({ space: 6 }) {
                this.KeyBarBtn('Ctrl', this.modBgColor(this.modCtrl), () => {
                  this.modCtrl = this.cycleModState(this.modCtrl, SCAN_LCTRL);
                })
                this.KeyBarBtn('Alt', this.modBgColor(this.modAlt), () => {
                  this.modAlt = this.cycleModState(this.modAlt, SCAN_LALT);
                })
                this.KeyBarBtn('Shift', this.modBgColor(this.modShift), () => {
                  this.modShift = this.cycleModState(this.modShift, SCAN_LSHIFT);
                })
                this.KeyBarBtn('Win', this.modBgColor(this.modWin), () => {
                  this.modWin = this.cycleModState(this.modWin, SCAN_LWIN);
                })
                this.KeyBarBtn('Esc', '#1E293B', () => this.sendKeyTap(SCAN_ESC))
                this.KeyBarBtn('Tab', '#1E293B', () => this.sendKeyTap(SCAN_TAB))
                this.KeyBarBtn('Del', '#1E293B', () => this.sendKeyTap(SCAN_DELETE))
                this.KeyBarBtn('Enter', '#1E293B', () => this.sendKeyTap(SCAN_ENTER))
                this.KeyBarBtn('←', '#1E293B', () => this.sendKeyTap(SCAN_LEFT))
                this.KeyBarBtn('↑', '#1E293B', () => this.sendKeyTap(SCAN_UP))
                this.KeyBarBtn('↓', '#1E293B', () => this.sendKeyTap(SCAN_DOWN))
                this.KeyBarBtn('→', '#1E293B', () => this.sendKeyTap(SCAN_RIGHT))
                this.KeyBarBtn('Ctrl+C', '#1E293B', () => this.sendCombo([SCAN_LCTRL], SCAN_C))
                this.KeyBarBtn('Ctrl+V', '#1E293B', () => this.sendCombo([SCAN_LCTRL], SCAN_V))
                this.KeyBarBtn('Alt+Tab', '#1E293B', () => this.sendCombo([SCAN_LALT], SCAN_TAB))
                this.KeyBarBtn('Win+D', '#1E293B', () => this.sendCombo([SCAN_LWIN], SCAN_D))
                this.KeyBarBtn('F11', '#1E293B', () => this.sendKeyTap(SCAN_F11))
              }
              .padding({ left: 10, right: 10, top: 6, bottom: 6 })
            }
            .scrollable(ScrollDirection.Horizontal)
            .scrollBar(BarState.Off)
            .backgroundColor('#D80F172A')
            .borderRadius(16)
            .margin({ left: 10, right: 10 })
          }
        }
        .position({ x: 0, y: '100%' })
        .markAnchor({ x: 0, y: '100%' })
        .padding({ bottom: 12 })
        .width('100%')
      }

      // 5. 多显示器选择浮层
      if (this.showDisplayPicker) {
        Column({ space: 10 }) {
          Text('选择远端显示器')
            .fontSize(15)
            .fontWeight(FontWeight.Bold)
            .fontColor('#F8FAFC')
          ForEach(this.remoteDisplays, (item: RemoteDisplayItem) => {
            Row() {
              Text(`${item.active ? '✓ ' : ''}${item.name} (${item.width}×${item.height})`)
                .fontSize(13)
                .fontColor(item.active ? '#0B1120' : '#F8FAFC')
                .fontWeight(item.active ? FontWeight.Bold : FontWeight.Normal)
            }
            .width('100%')
            .padding({ left: 14, right: 14, top: 10, bottom: 10 })
            .backgroundColor(item.active ? '#38BDF8' : '#1E293B')
            .borderRadius(10)
            .onClick(() => {
              astmora.viewerSelectDisplay(item.name);
              this.showDisplayPicker = false;
              this.toast(`已切换至 ${item.name}`);
            })
          }, (item: RemoteDisplayItem) => item.name)
          Button('取消')
            .width('100%')
            .height(36)
            .fontSize(13)
            .fontColor('#CBD5E1')
            .backgroundColor('#334155')
            .borderRadius(10)
            .onClick(() => {
              this.showDisplayPicker = false;
            })
        }
        .width(280)
        .padding(16)
        .backgroundColor('#EB0F172A')
        .borderRadius(16)
      }

      // 5b. 画面与分辨率选择浮层
      if (this.showResolutionPicker) {
        Column({ space: 8 }) {
          Column({ space: 2 }) {
            Text('画面与分辨率')
              .fontSize(15)
              .fontWeight(FontWeight.Bold)
              .fontColor('#F8FAFC')
            Text(`当前画面：${this.videoW} × ${this.videoH}`)
              .fontSize(12)
              .fontColor('#94A3B8')
          }
          .width('100%')
          .alignItems(HorizontalAlign.Start)
          .margin({ bottom: 2 })

          // 画面填充快捷切换（消除黑边）
          Row({ space: 6 }) {
            Button('铺满全屏')
              .layoutWeight(1)
              .height(34)
              .fontSize(12)
              .fontWeight(this.fitMode === FIT_STRETCH ? FontWeight.Bold : FontWeight.Medium)
              .fontColor(this.fitMode === FIT_STRETCH ? '#0B1120' : '#F8FAFC')
              .backgroundColor(this.fitMode === FIT_STRETCH ? '#38BDF8' : '#1E293B')
              .borderRadius(8)
              .onClick(() => this.setFitModeManual(FIT_STRETCH))

            Button('裁边等比')
              .layoutWeight(1)
              .height(34)
              .fontSize(12)
              .fontWeight(this.fitMode === FIT_COVER ? FontWeight.Bold : FontWeight.Medium)
              .fontColor(this.fitMode === FIT_COVER ? '#0B1120' : '#F8FAFC')
              .backgroundColor(this.fitMode === FIT_COVER ? '#38BDF8' : '#1E293B')
              .borderRadius(8)
              .onClick(() => this.setFitModeManual(FIT_COVER))

            Button('原比例')
              .layoutWeight(1)
              .height(34)
              .fontSize(12)
              .fontWeight(this.fitMode === FIT_CONTAIN ? FontWeight.Bold : FontWeight.Medium)
              .fontColor(this.fitMode === FIT_CONTAIN ? '#0B1120' : '#F8FAFC')
              .backgroundColor(this.fitMode === FIT_CONTAIN ? '#38BDF8' : '#1E293B')
              .borderRadius(8)
              .onClick(() => this.setFitModeManual(FIT_CONTAIN))
          }
          .width('100%')
          .margin({ bottom: 4 })

          Scroll() {
            Column({ space: 8 }) {
              ForEach(this.resolutionOptions, (opt: ResolutionOption) => {
                Row() {
                  Column({ space: 2 }) {
                    Text(opt.label)
                      .fontSize(13.5)
                      .fontWeight(FontWeight.Medium)
                      .fontColor(
                        (!opt.autoFit && this.videoW === opt.width && this.videoH === opt.height)
                          ? '#0B1120'
                          : '#F8FAFC'
                      )
                    Text(opt.sub)
                      .fontSize(11)
                      .fontColor(
                        (!opt.autoFit && this.videoW === opt.width && this.videoH === opt.height)
                          ? '#1E293B'
                          : '#94A3B8'
                      )
                  }
                  .alignItems(HorizontalAlign.Start)
                  .layoutWeight(1)

                  if (!opt.autoFit && this.videoW === opt.width && this.videoH === opt.height) {
                    Text('当前')
                      .fontSize(11)
                      .fontWeight(FontWeight.Bold)
                      .fontColor('#0B1120')
                  }
                }
                .width('100%')
                .padding({ left: 14, right: 14, top: 9, bottom: 9 })
                .backgroundColor(
                  (!opt.autoFit && this.videoW === opt.width && this.videoH === opt.height)
                    ? '#38BDF8'
                    : '#1E293B'
                )
                .borderRadius(10)
                .onClick(() => this.applyResolutionOption(opt))
              }, (opt: ResolutionOption) => opt.id)
            }
            .width('100%')
          }
          .scrollBar(BarState.Off)
          .constraintSize({ maxHeight: Math.max(180, this.stageH - 220) })
          .width('100%')

          Button('关闭')
            .width('100%')
            .height(36)
            .fontSize(13)
            .fontColor('#CBD5E1')
            .backgroundColor('#334155')
            .borderRadius(10)
            .margin({ top: 2 })
            .onClick(() => {
              this.showResolutionPicker = false;
            })
        }
        .width(300)
        .padding(16)
        .backgroundColor('#EB0F172A')
        .borderRadius(16)
      }

      // 6. 连接中或断开遮罩
      if (!this.connected) {
        Column({ space: 12 }) {
          Text(this.connectError.length > 0 ? this.connectError : `正在连接 ${this.targetTitle}…`)
            .fontSize(15)
            .fontColor('#F8FAFC')
            .textAlign(TextAlign.Center)
            .padding({ left: 24, right: 24 })
          if (this.linkLabel.length > 0 && this.connectError.length === 0) {
            Text(`${this.linkLabel} · ${this.targetAddr}`)
              .fontSize(12)
              .fontColor('#94A3B8')
          }
          if (this.connectError.length > 0) {
            Row({ space: 12 }) {
              Button('重试')
                .backgroundColor('#38BDF8')
                .fontColor('#0B1120')
                .fontWeight(FontWeight.Bold)
                .onClick(() => this.startConnection())
              Button('返回')
                .backgroundColor('#334155')
                .fontColor('#F8FAFC')
                .onClick(() => router.back())
            }
          }
        }
        .justifyContent(FlexAlign.Center)
        .alignItems(HorizontalAlign.Center)
        .width('100%')
        .height('100%')
        .backgroundColor('#D90B1120')
      }
    }
    .width('100%')
    .height('100%')
    .backgroundColor('#000000')
    .expandSafeArea([SafeAreaType.SYSTEM], [SafeAreaEdge.TOP, SafeAreaEdge.BOTTOM])
    .clip(true)
  }
}
