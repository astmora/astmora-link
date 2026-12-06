package ai.astmora.moralink;

import static org.junit.Assert.*;
import java.util.ArrayList;
import java.util.List;
import org.junit.Test;

public class TouchInputControllerTest {
    private static final class RecordingSink implements TouchInputController.Sink {
        final List<String> events = new ArrayList<>();
        int oneShotConsumed = 0;
        float lastScale = 1.0f;
        float lastPanX = 0f;
        float lastPanY = 0f;
        int cursorMoves = 0;

        @Override public void sendPointer(int normX, int normY) {
            events.add("P:" + normX + "," + normY);
        }

        @Override public void sendRelativePointer(int dx, int dy) {
            events.add("REL:" + dx + "," + dy);
        }

        @Override public void sendButton(int button, boolean pressed) {
            events.add("B:" + button + ":" + (pressed ? 1 : 0));
        }

        @Override public void sendWheel(int delta) {
            events.add("W:" + delta);
        }

        @Override public void sendReset() {
            events.add("RESET");
        }

        @Override public void onOneShotRightClickConsumed() {
            oneShotConsumed++;
        }

        @Override public void onViewportTransformChanged(float scale, float panX, float panY) {
            lastScale = scale;
            lastPanX = panX;
            lastPanY = panY;
        }

        @Override public void onVirtualCursorMoved(int normX, int normY) {
            cursorMoves++;
        }
    }

    private static final class ManualScheduler implements TouchInputController.Scheduler {
        Runnable pending;

        @Override public Object schedule(long delayMs, Runnable task) {
            pending = task;
            return task;
        }

        @Override public void cancel(Object token) {
            if (token == pending) {
                pending = null;
            }
        }

        void fire() {
            Runnable r = pending;
            pending = null;
            if (r != null) r.run();
        }
    }

    private static final class FakeClock implements TouchInputController.Clock {
        long ms = 1000L;

        @Override public long nowMs() {
            return ms;
        }
    }

    @Test
    public void singleTapAndOneShotRightClick() {
        RecordingSink sink = new RecordingSink();
        ManualScheduler sched = new ManualScheduler();
        TouchInputController ctrl = new TouchInputController(sink, sched);

        ctrl.onTouch(TouchInputController.ACTION_DOWN, 1, 500f, 500f, 0f, 0f, 1000, 1000, 1000, 1000);
        ctrl.onTouch(TouchInputController.ACTION_UP, 1, 502f, 501f, 0f, 0f, 1000, 1000, 1000, 1000);
        assertEquals(List.of("P:32932,32866", "B:1:1", "B:1:0"), sink.events);

        sink.events.clear();
        ctrl.setOneShotRightClick(true);
        ctrl.onTouch(TouchInputController.ACTION_DOWN, 1, 0f, 0f, 0f, 0f, 1000, 1000, 1000, 1000);
        ctrl.onTouch(TouchInputController.ACTION_UP, 1, 0f, 0f, 0f, 0f, 1000, 1000, 1000, 1000);
        assertFalse(ctrl.isOneShotRightClick());
        assertEquals(1, sink.oneShotConsumed);
        assertEquals(List.of("P:0,0", "B:2:1", "B:2:0"), sink.events);
    }

    @Test
    public void longPressTriggersRightClickAndDragAndPinchZoomWork() {
        RecordingSink sink = new RecordingSink();
        ManualScheduler sched = new ManualScheduler();
        TouchInputController ctrl = new TouchInputController(sink, sched);

        ctrl.onTouch(TouchInputController.ACTION_DOWN, 1, 500f, 500f, 0f, 0f, 1000, 1000, 1000, 1000);
        sched.fire();
        ctrl.onTouch(TouchInputController.ACTION_UP, 1, 500f, 500f, 0f, 0f, 1000, 1000, 1000, 1000);
        assertEquals(List.of("P:32800,32800", "B:2:1", "B:2:0"), sink.events);

        // 双指距离拉开触发捏合缩放
        sink.events.clear();
        ctrl.onTouch(TouchInputController.ACTION_DOWN, 1, 400f, 500f, 0f, 0f, 1000, 1000, 1000, 1000);
        ctrl.onTouch(TouchInputController.ACTION_POINTER_DOWN, 2, 400f, 500f, 600f, 500f, 1000, 1000, 1000, 1000);
        ctrl.onTouch(TouchInputController.ACTION_MOVE, 2, 300f, 500f, 700f, 500f, 1000, 1000, 1000, 1000);
        ctrl.onTouch(TouchInputController.ACTION_POINTER_UP, 2, 300f, 500f, 700f, 500f, 1000, 1000, 1000, 1000);
        ctrl.onTouch(TouchInputController.ACTION_UP, 1, 300f, 500f, 0f, 0f, 1000, 1000, 1000, 1000);
        assertTrue(sink.lastScale > 1.8f);

        ctrl.resetZoom();
        assertEquals(1.0f, sink.lastScale, 0.001f);

        // 未缩放时双指同距纵向滑动仍发 Wheel
        sink.events.clear();
        ctrl.onTouch(TouchInputController.ACTION_DOWN, 1, 200f, 200f, 0f, 0f, 1000, 1000, 1000, 1000);
        ctrl.onTouch(TouchInputController.ACTION_POINTER_DOWN, 2, 200f, 200f, 300f, 200f, 1000, 1000, 1000, 1000);
        ctrl.onTouch(TouchInputController.ACTION_MOVE, 2, 200f, 300f, 300f, 300f, 1000, 1000, 1000, 1000);
        ctrl.onTouch(TouchInputController.ACTION_POINTER_UP, 2, 200f, 300f, 300f, 300f, 1000, 1000, 1000, 1000);
        ctrl.onTouch(TouchInputController.ACTION_UP, 1, 200f, 300f, 0f, 0f, 1000, 1000, 1000, 1000);
        assertEquals(List.of("W:120"), sink.events);
    }

    @Test
    public void trackpadModeSupportsRelativeCursorTwoFingerRightClickDragAndWheel() {
        RecordingSink sink = new RecordingSink();
        ManualScheduler sched = new ManualScheduler();
        FakeClock clock = new FakeClock();
        TouchInputController ctrl = new TouchInputController(sink, sched, clock);
        ctrl.setMode(TouchInputController.MODE_TRACKPAD);

        // 单指移动光标 + 抬手不变点击
        ctrl.onTouch(TouchInputController.ACTION_DOWN, 1, 100f, 100f, 0f, 0f, 1000, 1000, 1920, 1080);
        ctrl.onTouch(TouchInputController.ACTION_MOVE, 1, 200f, 100f, 0f, 0f, 1000, 1000, 1920, 1080);
        ctrl.onTouch(TouchInputController.ACTION_UP, 1, 200f, 100f, 0f, 0f, 1000, 1000, 1920, 1080);
        assertTrue(ctrl.getCursorNormX() > 32768);
        assertEquals(1, sink.cursorMoves);
        assertFalse(sink.events.contains("B:1:1"));

        // 双指轻触右键
        sink.events.clear();
        clock.ms = 2000L;
        ctrl.onTouch(TouchInputController.ACTION_DOWN, 1, 100f, 100f, 0f, 0f, 1000, 1000, 1920, 1080);
        ctrl.onTouch(TouchInputController.ACTION_POINTER_DOWN, 2, 100f, 100f, 200f, 100f, 1000, 1000, 1920, 1080);
        clock.ms = 2080L;
        ctrl.onTouch(TouchInputController.ACTION_POINTER_UP, 2, 100f, 100f, 200f, 100f, 1000, 1000, 1920, 1080);
        ctrl.onTouch(TouchInputController.ACTION_UP, 1, 100f, 100f, 0f, 0f, 1000, 1000, 1920, 1080);
        assertTrue(sink.events.contains("B:2:1"));
        assertTrue(sink.events.contains("B:2:0"));

        // 单指轻触左键 -> 双击按住拖拽
        sink.events.clear();
        clock.ms = 3000L;
        ctrl.onTouch(TouchInputController.ACTION_DOWN, 1, 300f, 300f, 0f, 0f, 1000, 1000, 1920, 1080);
        ctrl.onTouch(TouchInputController.ACTION_UP, 1, 300f, 300f, 0f, 0f, 1000, 1000, 1920, 1080);
        clock.ms = 3120L;
        ctrl.onTouch(TouchInputController.ACTION_DOWN, 1, 302f, 302f, 0f, 0f, 1000, 1000, 1920, 1080);
        ctrl.onTouch(TouchInputController.ACTION_MOVE, 1, 350f, 320f, 0f, 0f, 1000, 1000, 1920, 1080);
        ctrl.onTouch(TouchInputController.ACTION_UP, 1, 350f, 320f, 0f, 0f, 1000, 1000, 1920, 1080);
        assertTrue(sink.events.indexOf("B:1:1") < sink.events.lastIndexOf("B:1:0"));
    }

    @Test
    public void gameRelativeModeEmitsRelativeDeltasAndHoldFire() {
        RecordingSink sink = new RecordingSink();
        ManualScheduler sched = new ManualScheduler();
        FakeClock clock = new FakeClock();
        TouchInputController ctrl = new TouchInputController(sink, sched, clock);
        ctrl.setMode(TouchInputController.MODE_GAME_RELATIVE);
        assertEquals(List.of("RESET"), sink.events);
        sink.events.clear();

        ctrl.onTouch(TouchInputController.ACTION_DOWN, 1, 500f, 500f, 0f, 0f, 1000, 1000, 1920, 1080);
        sched.fire(); // 长按进入按住开火同时可拖动准星
        ctrl.onTouch(TouchInputController.ACTION_MOVE, 1, 600f, 500f, 0f, 0f, 1000, 1000, 1920, 1080);
        ctrl.onTouch(TouchInputController.ACTION_UP, 1, 600f, 500f, 0f, 0f, 1000, 1000, 1920, 1080);
        assertEquals(List.of("B:1:1", "REL:135,0", "B:1:0"), sink.events);
    }
}
