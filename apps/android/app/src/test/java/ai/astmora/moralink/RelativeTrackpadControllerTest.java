package ai.astmora.moralink;

import static org.junit.Assert.*;

import java.util.ArrayList;
import java.util.List;
import org.junit.Test;

public class RelativeTrackpadControllerTest {
    private static final class RecordingSink implements RelativeTrackpadController.Sink {
        final List<String> events = new ArrayList<>();
        int sumDx = 0;
        int sumDy = 0;
        int sumWheel = 0;
        boolean dragging = false;

        @Override
        public void sendRelativePointer(int dx, int dy) {
            sumDx += dx;
            sumDy += dy;
            events.add("REL:" + dx + "," + dy);
        }

        @Override
        public void sendButton(int button, boolean pressed) {
            events.add("B:" + button + ":" + (pressed ? 1 : 0));
        }

        @Override
        public void sendWheel(int delta) {
            sumWheel += delta;
            events.add("W:" + delta);
        }

        @Override
        public void sendReset() {
            events.add("RESET");
        }

        @Override
        public void onHaptic(int kind) {
            // no-op for unit tests
        }

        @Override
        public void onDragStateChanged(boolean dragging) {
            this.dragging = dragging;
        }
    }

    private static final class ManualClock implements RelativeTrackpadController.Clock {
        long now = 1000L;

        @Override
        public long nowMs() {
            return now;
        }
    }

    @Test
    public void singleTapEmitsLeftClick() {
        RecordingSink sink = new RecordingSink();
        ManualClock clock = new ManualClock();
        RelativeTrackpadController ctrl = new RelativeTrackpadController(sink, 3.0f, clock);

        ctrl.onPadTouch(RelativeTrackpadController.ACTION_DOWN, 1, 100, 100, 100, 100);
        clock.now += 60;
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_UP, 1, 104, 102, 104, 102);

        assertEquals(List.of("B:1:1", "B:1:0"), sink.events);
    }

    @Test
    public void singleFingerMoveEmitsRelativePointerWithoutClick() {
        RecordingSink sink = new RecordingSink();
        ManualClock clock = new ManualClock();
        RelativeTrackpadController ctrl = new RelativeTrackpadController(sink, 2.0f, clock);

        ctrl.onPadTouch(RelativeTrackpadController.ACTION_DOWN, 1, 100, 100, 100, 100);
        clock.now += 16;
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_MOVE, 1, 130, 110, 130, 110);
        clock.now += 16;
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_MOVE, 1, 160, 120, 160, 120);
        clock.now += 16;
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_UP, 1, 160, 120, 160, 120);

        assertTrue("expected positive dx", sink.sumDx > 0);
        assertTrue("expected positive dy", sink.sumDy > 0);
        assertFalse("move must not emit click", sink.events.contains("B:1:1"));
    }

    @Test
    public void doubleTapAndDragHoldsLeftButtonUntilLift() {
        RecordingSink sink = new RecordingSink();
        ManualClock clock = new ManualClock();
        RelativeTrackpadController ctrl = new RelativeTrackpadController(sink, 2.0f, clock);

        // First tap
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_DOWN, 1, 200, 200, 200, 200);
        clock.now += 50;
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_UP, 1, 200, 200, 200, 200);

        // Second tap within 260ms, then drag
        clock.now += 120;
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_DOWN, 1, 204, 202, 204, 202);
        assertTrue(ctrl.isDragging());
        clock.now += 20;
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_MOVE, 1, 260, 230, 260, 230);
        assertTrue(sink.dragging);
        clock.now += 20;
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_UP, 1, 260, 230, 260, 230);

        assertFalse(ctrl.isDragging());
        assertFalse(sink.dragging);
        assertEquals("B:1:1", sink.events.get(0));
        assertEquals("B:1:0", sink.events.get(1));
        assertEquals("B:1:1", sink.events.get(2));
        assertTrue(sink.events.get(3).startsWith("REL:"));
        assertEquals("B:1:0", sink.events.get(sink.events.size() - 1));
    }

    @Test
    public void twoFingerTapEmitsRightClickAndNoLeftClick() {
        RecordingSink sink = new RecordingSink();
        ManualClock clock = new ManualClock();
        RelativeTrackpadController ctrl = new RelativeTrackpadController(sink, 3.0f, clock);

        ctrl.onPadTouch(RelativeTrackpadController.ACTION_DOWN, 1, 100, 100, 100, 100);
        clock.now += 15;
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_POINTER_DOWN, 2, 100, 100, 200, 100);
        clock.now += 60;
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_POINTER_UP, 2, 102, 101, 201, 100);
        clock.now += 15;
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_UP, 1, 102, 101, 102, 101);

        assertEquals(List.of("B:2:1", "B:2:0"), sink.events);
    }

    @Test
    public void twoFingerVerticalSlideEmitsScrollRespectingNaturalSetting() {
        RecordingSink sink = new RecordingSink();
        ManualClock clock = new ManualClock();
        RelativeTrackpadController ctrl = new RelativeTrackpadController(sink, 2.0f, clock);

        ctrl.setNaturalScroll(true);
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_DOWN, 1, 100, 200, 100, 200);
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_POINTER_DOWN, 2, 100, 200, 200, 200);
        clock.now += 20;
        // Fingers slide up (negative dy) -> natural scroll sends negative wheel delta
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_MOVE, 2, 100, 120, 200, 120);
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_POINTER_UP, 2, 100, 120, 200, 120);
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_UP, 1, 100, 120, 100, 120);
        assertTrue("natural scroll up should emit negative wheel", sink.sumWheel < 0);

        // Classic scroll reverses direction
        sink.events.clear();
        sink.sumWheel = 0;
        ctrl.setNaturalScroll(false);
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_DOWN, 1, 100, 200, 100, 200);
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_POINTER_DOWN, 2, 100, 200, 200, 200);
        clock.now += 20;
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_MOVE, 2, 100, 120, 200, 120);
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_POINTER_UP, 2, 100, 120, 200, 120);
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_UP, 1, 100, 120, 100, 120);
        assertTrue("classic scroll up should emit positive wheel", sink.sumWheel > 0);
    }

    @Test
    public void threeFingerTapEmitsMiddleClick() {
        RecordingSink sink = new RecordingSink();
        ManualClock clock = new ManualClock();
        RelativeTrackpadController ctrl = new RelativeTrackpadController(sink, 3.0f, clock);

        ctrl.onPadTouch(RelativeTrackpadController.ACTION_DOWN, 1, 100, 100, 100, 100);
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_POINTER_DOWN, 2, 100, 100, 180, 100);
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_POINTER_DOWN, 3, 100, 100, 180, 100);
        clock.now += 70;
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_POINTER_UP, 3, 101, 100, 180, 100);
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_POINTER_UP, 2, 101, 100, 180, 100);
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_UP, 1, 101, 100, 101, 100);

        assertEquals(List.of("B:3:1", "B:3:0"), sink.events);
    }

    @Test
    public void scrollStripScrollsWithSingleFinger() {
        RecordingSink sink = new RecordingSink();
        ManualClock clock = new ManualClock();
        RelativeTrackpadController ctrl = new RelativeTrackpadController(sink, 2.0f, clock);

        ctrl.onScrollStripTouch(RelativeTrackpadController.ACTION_DOWN, 300);
        ctrl.onScrollStripTouch(RelativeTrackpadController.ACTION_MOVE, 200);
        ctrl.onScrollStripTouch(RelativeTrackpadController.ACTION_UP, 200);

        assertTrue("scroll strip upward drag should emit negative wheel", sink.sumWheel < 0);
    }

    @Test
    public void cancelAllReleasesActiveDragAndSendsReset() {
        RecordingSink sink = new RecordingSink();
        ManualClock clock = new ManualClock();
        RelativeTrackpadController ctrl = new RelativeTrackpadController(sink, 2.0f, clock);

        ctrl.onPadTouch(RelativeTrackpadController.ACTION_DOWN, 1, 100, 100, 100, 100);
        clock.now += 40;
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_UP, 1, 100, 100, 100, 100);
        clock.now += 100;
        ctrl.onPadTouch(RelativeTrackpadController.ACTION_DOWN, 1, 100, 100, 100, 100);
        assertTrue(ctrl.isDragging());

        ctrl.cancelAll();
        assertFalse(ctrl.isDragging());
        assertEquals("B:1:0", sink.events.get(sink.events.size() - 2));
        assertEquals("RESET", sink.events.get(sink.events.size() - 1));
    }
}
