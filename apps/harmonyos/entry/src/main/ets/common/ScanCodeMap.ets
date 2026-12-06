/**
 * 鸿蒙物理按键 KeyCode (KeyCode.KEYCODE_*) 到 Windows IBM Set-1 扫描码映射，
 * 与桌面端 `apps/viewer/src/imp.rs` 和 Android `ScanCodeMap.java` 保持完全一致。
 */
export const SCAN_ESC: number = 0x0001;
export const SCAN_BACKSPACE: number = 0x000e;
export const SCAN_TAB: number = 0x000f;
export const SCAN_ENTER: number = 0x001c;
export const SCAN_LCTRL: number = 0x001d;
export const SCAN_LSHIFT: number = 0x002a;
export const SCAN_LALT: number = 0x0038;
export const SCAN_SPACE: number = 0x0039;
export const SCAN_C: number = 0x002e;
export const SCAN_V: number = 0x002f;
export const SCAN_A: number = 0x001e;
export const SCAN_X: number = 0x002d;
export const SCAN_Z: number = 0x002c;
export const SCAN_DELETE: number = 0xe053;
export const SCAN_LWIN: number = 0xe05b;
export const SCAN_UP: number = 0xe048;
export const SCAN_DOWN: number = 0xe050;
export const SCAN_LEFT: number = 0xe04b;
export const SCAN_RIGHT: number = 0xe04d;

export function ohosKeyCodeToScanCode(keyCode: number): number {
  // 数字 0..9: 2000..2009
  if (keyCode === 2000) return 0x000b;
  if (keyCode >= 2001 && keyCode <= 2009) {
    return 0x0002 + (keyCode - 2001);
  }
  // 字母 A..Z: 2017..2042
  switch (keyCode) {
    case 2017: return 0x001e; // A
    case 2018: return 0x0030; // B
    case 2019: return 0x002e; // C
    case 2020: return 0x0020; // D
    case 2021: return 0x0012; // E
    case 2022: return 0x0021; // F
    case 2023: return 0x0022; // G
    case 2024: return 0x0023; // H
    case 2025: return 0x0017; // I
    case 2026: return 0x0024; // J
    case 2027: return 0x0025; // K
    case 2028: return 0x0026; // L
    case 2029: return 0x0032; // M
    case 2030: return 0x0031; // N
    case 2031: return 0x0018; // O
    case 2032: return 0x0019; // P
    case 2033: return 0x0010; // Q
    case 2034: return 0x0013; // R
    case 2035: return 0x001f; // S
    case 2036: return 0x0014; // T
    case 2037: return 0x0016; // U
    case 2038: return 0x002f; // V
    case 2039: return 0x0011; // W
    case 2040: return 0x002d; // X
    case 2041: return 0x0015; // Y
    case 2042: return 0x002c; // Z
    case 2012: return SCAN_UP;
    case 2013: return SCAN_DOWN;
    case 2014: return SCAN_LEFT;
    case 2015: return SCAN_RIGHT;
    case 2043: return 0x0033; // Comma
    case 2044: return 0x0034; // Period
    case 2045: return 0x0038; // AltLeft
    case 2046: return 0xe038; // AltRight
    case 2047: return 0x002a; // ShiftLeft
    case 2048: return 0x0036; // ShiftRight
    case 2049: return SCAN_TAB;
    case 2050: return SCAN_SPACE;
    case 2054: return SCAN_ENTER;
    case 2055: return SCAN_BACKSPACE;
    case 2056: return 0x0029; // Grave
    case 2057: return 0x000c; // Minus
    case 2058: return 0x000d; // Equals
    case 2059: return 0x001a; // LeftBracket
    case 2060: return 0x001b; // RightBracket
    case 2061: return 0x002b; // Backslash
    case 2062: return 0x0027; // Semicolon
    case 2063: return 0x0028; // Apostrophe
    case 2064: return 0x0035; // Slash
    case 2068: return 0xe049; // PageUp
    case 2069: return 0xe051; // PageDown
    case 2070: return SCAN_ESC;
    case 2071: return SCAN_DELETE;
    case 2072: return SCAN_LCTRL;
    case 2073: return 0xe01d; // CtrlRight
    case 2074: return 0x003a; // CapsLock
    case 2076: return SCAN_LWIN;
    case 2077: return 0xe05c; // MetaRight
    case 2081: return 0xe047; // MoveHome
    case 2082: return 0xe04f; // MoveEnd
    case 2083: return 0xe052; // Insert
    case 2090: return 0x003b; // F1
    case 2091: return 0x003c; // F2
    case 2092: return 0x003d; // F3
    case 2093: return 0x003e; // F4
    case 2094: return 0x003f; // F5
    case 2095: return 0x0040; // F6
    case 2096: return 0x0041; // F7
    case 2097: return 0x0042; // F8
    case 2098: return 0x0043; // F9
    case 2099: return 0x0044; // F10
    case 2100: return 0x0057; // F11
    case 2101: return 0x0058; // F12
    default: return 0;
  }
}
