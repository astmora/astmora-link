package ai.astmora.moralink;

import static org.junit.Assert.*;
import org.junit.Test;

public class ScanCodeMapTest {
    @Test
    public void mapsAsciiCharactersAndShiftState() {
        assertArrayEquals(new int[] { 0x001e, 0 }, ScanCodeMap.fromUnicodeChar('a'));
        assertArrayEquals(new int[] { 0x001e, 1 }, ScanCodeMap.fromUnicodeChar('A'));
        assertArrayEquals(new int[] { 0x0002, 0 }, ScanCodeMap.fromUnicodeChar('1'));
        assertArrayEquals(new int[] { 0x0002, 1 }, ScanCodeMap.fromUnicodeChar('!'));
        assertArrayEquals(new int[] { 0x001c, 0 }, ScanCodeMap.fromUnicodeChar('\n'));
        assertNull(ScanCodeMap.fromUnicodeChar('中'));
    }

    @Test
    public void mapsAndroidKeyCodesToIbmSet1() {
        assertEquals(0x0001, ScanCodeMap.fromAndroidKeyCode(111)); // ESC
        assertEquals(0x001c, ScanCodeMap.fromAndroidKeyCode(66));  // ENTER
        assertEquals(0x000e, ScanCodeMap.fromAndroidKeyCode(67));  // BACKSPACE
        assertEquals(0xe048, ScanCodeMap.fromAndroidKeyCode(19));  // UP
        assertEquals(0xe05b, ScanCodeMap.fromAndroidKeyCode(117)); // META_LEFT
        assertEquals(0x0058, ScanCodeMap.fromAndroidKeyCode(142)); // F12
    }
}
