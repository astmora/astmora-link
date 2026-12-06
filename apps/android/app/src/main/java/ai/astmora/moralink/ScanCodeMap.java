package ai.astmora.moralink;

/**
 * Android KeyCode 与 Unicode 字符到 IBM Set-1 扫描码的映射（与桌面端 imp.rs 一致）。
 */
public final class ScanCodeMap {
    public static final int SHIFT_LEFT = 0x002a;
    public static final int CTRL_LEFT = 0x001d;
    public static final int ALT_LEFT = 0x0038;
    public static final int META_LEFT = 0xe05b;

    private ScanCodeMap() {}

    /**
     * 将 ASCII / 控制字符转换为 `[scanCode, needsShift(0/1)]`；不支持返回 `null`。
     */
    public static int[] fromUnicodeChar(int ch) {
        if (ch >= 'a' && ch <= 'z') {
            return new int[] { letterScanCode(ch - 'a'), 0 };
        }
        if (ch >= 'A' && ch <= 'Z') {
            return new int[] { letterScanCode(ch - 'A'), 1 };
        }
        if (ch >= '1' && ch <= '9') {
            return new int[] { 0x0002 + (ch - '1'), 0 };
        }
        if (ch == '0') {
            return new int[] { 0x000b, 0 };
        }
        switch (ch) {
            case ' ': return new int[] { 0x0039, 0 };
            case '\n':
            case '\r': return new int[] { 0x001c, 0 };
            case '\t': return new int[] { 0x000f, 0 };
            case '-': return new int[] { 0x000c, 0 };
            case '_': return new int[] { 0x000c, 1 };
            case '=': return new int[] { 0x000d, 0 };
            case '+': return new int[] { 0x000d, 1 };
            case '[': return new int[] { 0x001a, 0 };
            case '{': return new int[] { 0x001a, 1 };
            case ']': return new int[] { 0x001b, 0 };
            case '}': return new int[] { 0x001b, 1 };
            case '\\': return new int[] { 0x002b, 0 };
            case '|': return new int[] { 0x002b, 1 };
            case ';': return new int[] { 0x0027, 0 };
            case ':': return new int[] { 0x0027, 1 };
            case '\'': return new int[] { 0x0028, 0 };
            case '"': return new int[] { 0x0028, 1 };
            case '`': return new int[] { 0x0029, 0 };
            case '~': return new int[] { 0x0029, 1 };
            case ',': return new int[] { 0x0033, 0 };
            case '<': return new int[] { 0x0033, 1 };
            case '.': return new int[] { 0x0034, 0 };
            case '>': return new int[] { 0x0034, 1 };
            case '/': return new int[] { 0x0035, 0 };
            case '?': return new int[] { 0x0035, 1 };
            case '!': return new int[] { 0x0002, 1 };
            case '@': return new int[] { 0x0003, 1 };
            case '#': return new int[] { 0x0004, 1 };
            case '$': return new int[] { 0x0005, 1 };
            case '%': return new int[] { 0x0006, 1 };
            case '^': return new int[] { 0x0007, 1 };
            case '&': return new int[] { 0x0008, 1 };
            case '*': return new int[] { 0x0009, 1 };
            case '(': return new int[] { 0x000a, 1 };
            case ')': return new int[] { 0x000b, 1 };
            default: return null;
        }
    }

    /**
     * 将 Android `KeyEvent.KEYCODE_*` 常量映射到 IBM Set-1 扫描码，未匹配返回 `0`。
     */
    public static int fromAndroidKeyCode(int keyCode) {
        if (keyCode >= 29 && keyCode <= 54) {
            return letterScanCode(keyCode - 29);
        }
        if (keyCode >= 8 && keyCode <= 16) {
            // KEYCODE_1(8)..KEYCODE_9(16)
            return 0x0002 + (keyCode - 8);
        }
        if (keyCode >= 131 && keyCode <= 140) {
            // KEYCODE_F1(131)..KEYCODE_F10(140)
            return 0x003b + (keyCode - 131);
        }
        switch (keyCode) {
            case 7: return 0x000b;   // KEYCODE_0
            case 19: return 0xe048;  // DPAD_UP
            case 20: return 0xe050;  // DPAD_DOWN
            case 21: return 0xe04b;  // DPAD_LEFT
            case 22: return 0xe04d;  // DPAD_RIGHT
            case 55: return 0x0033;  // COMMA
            case 56: return 0x0034;  // PERIOD
            case 57: return ALT_LEFT;
            case 58: return 0xe038;  // ALT_RIGHT
            case 59: return SHIFT_LEFT;
            case 60: return 0x0036;  // SHIFT_RIGHT
            case 61: return 0x000f;  // TAB
            case 62: return 0x0039;  // SPACE
            case 66: return 0x001c;  // ENTER
            case 67: return 0x000e;  // DEL (Backspace)
            case 68: return 0x0029;  // GRAVE
            case 69: return 0x000c;  // MINUS
            case 70: return 0x000d;  // EQUALS
            case 71: return 0x001a;  // LEFT_BRACKET
            case 72: return 0x001b;  // RIGHT_BRACKET
            case 73: return 0x002b;  // BACKSLASH
            case 74: return 0x0027;  // SEMICOLON
            case 75: return 0x0028;  // APOSTROPHE
            case 76: return 0x0035;  // SLASH
            case 92: return 0xe049;  // PAGE_UP
            case 93: return 0xe051;  // PAGE_DOWN
            case 111: return 0x0001; // ESCAPE
            case 112: return 0xe053; // FORWARD_DEL
            case 113: return CTRL_LEFT;
            case 114: return 0xe01d; // CTRL_RIGHT
            case 115: return 0x003a; // CAPS_LOCK
            case 117: return META_LEFT;
            case 118: return 0xe05c; // META_RIGHT
            case 120: return 0xe037; // SYSRQ
            case 122: return 0xe047; // MOVE_HOME
            case 123: return 0xe04f; // MOVE_END
            case 124: return 0xe052; // INSERT
            case 141: return 0x0057; // F11
            case 142: return 0x0058; // F12
            default: return 0;
        }
    }

    private static int letterScanCode(int alphaIndex) {
        switch (alphaIndex) {
            case 0: return 0x001e;  // A
            case 1: return 0x0030;  // B
            case 2: return 0x002e;  // C
            case 3: return 0x0020;  // D
            case 4: return 0x0012;  // E
            case 5: return 0x0021;  // F
            case 6: return 0x0022;  // G
            case 7: return 0x0023;  // H
            case 8: return 0x0017;  // I
            case 9: return 0x0024;  // J
            case 10: return 0x0025; // K
            case 11: return 0x0026; // L
            case 12: return 0x0032; // M
            case 13: return 0x0031; // N
            case 14: return 0x0018; // O
            case 15: return 0x0019; // P
            case 16: return 0x0010; // Q
            case 17: return 0x0013; // R
            case 18: return 0x001f; // S
            case 19: return 0x0014; // T
            case 20: return 0x0016; // U
            case 21: return 0x002f; // V
            case 22: return 0x0011; // W
            case 23: return 0x002d; // X
            case 24: return 0x0015; // Y
            case 25: return 0x002c; // Z
            default: return 0;
        }
    }
}
