import { useEffect, useState, type MouseEvent } from 'react';
import type {
  NativeDesktopWindowBridge,
  NativeWindowStateSnapshot,
} from '../components/app/types';

export function getNativeWindowBridge(): NativeDesktopWindowBridge | null {
  if (typeof window === 'undefined') return null;
  const bridge = window.__MORALINK_NATIVE_WINDOW__;
  return bridge && bridge.frameless ? bridge : null;
}

export function isNativeFramelessWindow(): boolean {
  return getNativeWindowBridge() !== null;
}

export function useNativeWindowState(): NativeWindowStateSnapshot & { frameless: boolean } {
  const [frameless, setFrameless] = useState<boolean>(() => isNativeFramelessWindow());
  const [state, setState] = useState<NativeWindowStateSnapshot>(() => {
    const b = getNativeWindowBridge();
    return {
      maximized: b ? Boolean(b.isMaximized?.()) : false,
      focused: b ? Boolean(b.isFocused?.()) : true,
    };
  });

  useEffect(() => {
    const bridge = getNativeWindowBridge();
    if (!bridge) {
      setFrameless(false);
      return;
    }
    setFrameless(true);
    setState({
      maximized: Boolean(bridge.isMaximized?.()),
      focused: Boolean(bridge.isFocused?.()),
    });
    if (typeof bridge.subscribe === 'function') {
      return bridge.subscribe((next) => {
        setState({
          maximized: Boolean(next.maximized),
          focused: Boolean(next.focused),
        });
      });
    }
    return undefined;
  }, []);

  return { frameless, ...state };
}

export function startNativeWindowDrag(): void {
  getNativeWindowBridge()?.startDrag?.();
}

export function startNativeWindowResize(dir: 'n' | 'nw' | 'ne'): void {
  getNativeWindowBridge()?.startResize?.(dir);
}

export function minimizeNativeWindow(): void {
  getNativeWindowBridge()?.minimize?.();
}

export function toggleNativeWindowMaximize(): void {
  getNativeWindowBridge()?.toggleMaximize?.();
}

export function closeNativeWindow(): void {
  getNativeWindowBridge()?.close?.();
}

export function setNativeWindowTheme(mode: 'dark' | 'light'): void {
  getNativeWindowBridge()?.setTheme?.(mode);
}

export function subscribeNativeNavKey(fn: (dir: 'back' | 'forward') => void): () => void {
  const bridge = getNativeWindowBridge();
  if (!bridge || typeof bridge.onNavKey !== 'function') return () => {};
  return bridge.onNavKey(fn);
}

export function subscribeNativeDeepLink(fn: (url: string) => boolean | void): () => void {
  const bridge = getNativeWindowBridge();
  if (!bridge || typeof bridge.onDeepLink !== 'function') return () => {};
  return bridge.onDeepLink(fn);
}

const NO_DRAG_SELECTOR =
  'button, a, input, textarea, select, [role="tab"], [role="button"], [role="menuitem"], [data-no-drag="true"]';

/**
 * Initiates native OS window dragging (single click) or maximize toggle (double click)
 * when left-clicking empty, non-interactive titlebar surface inside a frameless WebView shell.
 */
export function handleTitleBarMouseDown(e: MouseEvent<HTMLElement>): void {
  const bridge = getNativeWindowBridge();
  if (!bridge || e.button !== 0) return;
  const target = e.target as HTMLElement | null;
  if (target?.closest(NO_DRAG_SELECTOR)) return;

  if (e.detail >= 2) {
    e.preventDefault();
    bridge.toggleMaximize();
  } else if (e.detail === 1) {
    bridge.startDrag();
  }
}
