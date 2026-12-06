/**
 * Global desktop-native interaction guards.
 *
 * Strips away telltale browser behaviors when MoraLink runs as a standalone desktop app
 * (Edge/Chrome `--app` or WebView2):
 *  - Suppresses the browser default right-click menu on non-editable chrome/cards/whitespace
 *    while preserving native text-editing context menus inside inputs, textareas, xterm, and
 *    when the user has explicitly selected text.
 *  - Blocks accidental browser-only shortcuts (F5 / Ctrl+R full-page white flash reload,
 *    Ctrl+P print dialog, Ctrl+S save HTML, Alt+Left/Right browser history, Ctrl+Wheel zoom).
 *  - Prevents dropping a file outside an upload dropzone from navigating the window away.
 */

function isEditableElement(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  if (target.isContentEditable) return true;
  const tag = target.tagName;
  if (tag === 'INPUT' || tag === 'TEXTAREA') return true;
  if (target.closest('.xterm, [data-allow-contextmenu="true"]')) return true;
  return false;
}

export function installDesktopNativeGuards(): () => void {
  if (typeof window === 'undefined') return () => {};

  const onContextMenu = (e: MouseEvent) => {
    // Allow custom React context menus (they call preventDefault themselves) and allow
    // native copy/paste menu inside inputs, xterm, or when text is actively selected.
    if (e.defaultPrevented) return;
    if (isEditableElement(e.target)) return;
    const sel = window.getSelection()?.toString().trim();
    if (sel) return;
    e.preventDefault();
  };

  const onKeyDown = (e: KeyboardEvent) => {
    const mod = e.ctrlKey || e.metaKey;
    const key = e.key.toLowerCase();

    // Never interfere with xterm interactive terminal shortcuts other than browser zoom/print/save.
    const inXterm = e.target instanceof HTMLElement && Boolean(e.target.closest('.xterm'));

    // Block browser Print & Save-HTML dialogs everywhere.
    if (mod && !e.shiftKey && !e.altKey && (key === 'p' || key === 's')) {
      if (!inXterm) {
        e.preventDefault();
      }
      return;
    }

    // Block browser-zoom shortcuts (`Ctrl + / - / = / 0`) outside xterm so layout stays crisp.
    if (mod && !e.altKey && (key === '=' || key === '+' || key === '-' || key === '0')) {
      if (!inXterm) {
        e.preventDefault();
      }
      return;
    }

    // Block white-flash full-page reload (F5 / Ctrl+R without Shift; allow Ctrl+Shift+R hard reload for power users).
    if (e.key === 'F5' || (mod && !e.shiftKey && !e.altKey && key === 'r')) {
      if (!inXterm) {
        e.preventDefault();
      }
      return;
    }

    // Block Alt+Left / Alt+Right browser back/forward navigation.
    if (e.altKey && !mod && (e.key === 'ArrowLeft' || e.key === 'ArrowRight')) {
      if (!inXterm) {
        e.preventDefault();
      }
    }
  };

  const onWheel = (e: WheelEvent) => {
    // Prevent Ctrl+Scroll from zooming the entire desktop UI out of proportion.
    if (e.ctrlKey || e.metaKey) {
      e.preventDefault();
    }
  };

  const onDragOver = (e: DragEvent) => {
    // Prevent browser from navigating to dropped files when dropped outside SFTP/upload zones.
    if (e.dataTransfer?.types.includes('Files')) {
      e.preventDefault();
    }
  };

  const onDrop = (e: DragEvent) => {
    if (!e.defaultPrevented && e.dataTransfer?.types.includes('Files')) {
      e.preventDefault();
    }
  };

  const onMouseBackForward = (e: MouseEvent) => {
    // Prevent WebView/browser XButton1/XButton2 (side mouse buttons) from triggering page history navigation.
    if (e.button === 3 || e.button === 4) {
      e.preventDefault();
    }
  };

  window.addEventListener('contextmenu', onContextMenu);
  window.addEventListener('keydown', onKeyDown, true);
  window.addEventListener('mousedown', onMouseBackForward, true);
  window.addEventListener('mouseup', onMouseBackForward, true);
  window.addEventListener('auxclick', onMouseBackForward, true);
  window.addEventListener('wheel', onWheel, { passive: false });
  window.addEventListener('dragover', onDragOver);
  window.addEventListener('drop', onDrop);

  return () => {
    window.removeEventListener('contextmenu', onContextMenu);
    window.removeEventListener('keydown', onKeyDown, true);
    window.removeEventListener('mousedown', onMouseBackForward, true);
    window.removeEventListener('mouseup', onMouseBackForward, true);
    window.removeEventListener('auxclick', onMouseBackForward, true);
    window.removeEventListener('wheel', onWheel);
    window.removeEventListener('dragover', onDragOver);
    window.removeEventListener('drop', onDrop);
  };
}
