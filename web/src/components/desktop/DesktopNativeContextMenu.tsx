import { useEffect, useState } from 'react';
import {
  ClipboardPaste,
  Copy,
  ExternalLink,
  Link2,
  Scissors,
  TextSelect,
} from 'lucide-react';
import {
  MOD_KEY_LABEL,
  readClipboardText,
  writeClipboardText,
} from '../../lib/clipboard';
import { AssetContextMenu, type ContextMenuEntry } from './AssetContextMenu';

export interface DesktopNativeContextMenuProps {
  enabled: boolean;
  onNotify?: (text: string, tone?: 'default' | 'error') => void;
}

const NON_TEXT_INPUT_TYPES = new Set([
  'button',
  'checkbox',
  'color',
  'date',
  'datetime-local',
  'file',
  'hidden',
  'image',
  'month',
  'radio',
  'range',
  'reset',
  'submit',
  'time',
  'week',
]);

type EditableTarget =
  | {
      kind: 'input';
      el: HTMLInputElement | HTMLTextAreaElement;
      readOnly: boolean;
      isPassword: boolean;
      selStart: number | null;
      selEnd: number | null;
      selectedText: string;
      hasValue: boolean;
    }
  | {
      kind: 'contenteditable';
      el: HTMLElement;
      readOnly: false;
      isPassword: false;
      savedRange: Range | null;
      selectedText: string;
      hasValue: boolean;
    };

function resolveTargetElement(target: EventTarget | null): Element | null {
  if (target instanceof Element) return target;
  if (target instanceof Node) return target.parentElement;
  return null;
}

function isTextInputElement(el: Element): el is HTMLInputElement | HTMLTextAreaElement {
  if (el instanceof HTMLTextAreaElement) return true;
  if (el instanceof HTMLInputElement) {
    return !NON_TEXT_INPUT_TYPES.has((el.type || 'text').toLowerCase());
  }
  return false;
}

function findEditableTarget(targetEl: Element | null): EditableTarget | null {
  if (!targetEl) return null;

  const inputOrArea = targetEl.closest('input, textarea');
  if (inputOrArea && isTextInputElement(inputOrArea)) {
    const readOnly = inputOrArea.readOnly || inputOrArea.disabled;
    const isPassword =
      inputOrArea instanceof HTMLInputElement &&
      inputOrArea.type.toLowerCase() === 'password';

    let selStart: number | null = null;
    let selEnd: number | null = null;
    try {
      selStart = inputOrArea.selectionStart;
      selEnd = inputOrArea.selectionEnd;
    } catch {
      selStart = null;
      selEnd = null;
    }

    const selectedText =
      typeof selStart === 'number' && typeof selEnd === 'number'
        ? inputOrArea.value.slice(selStart, selEnd)
        : window.getSelection()?.toString() || '';

    return {
      kind: 'input',
      el: inputOrArea,
      readOnly,
      isPassword,
      selStart,
      selEnd,
      selectedText,
      hasValue: inputOrArea.value.length > 0,
    };
  }

  const editableHost = targetEl.closest('[contenteditable]');
  if (editableHost instanceof HTMLElement && editableHost.isContentEditable) {
    const sel = window.getSelection();
    const selectedText = sel?.toString() || '';
    const savedRange =
      sel && sel.rangeCount > 0 && editableHost.contains(sel.getRangeAt(0).commonAncestorContainer)
        ? sel.getRangeAt(0).cloneRange()
        : null;

    return {
      kind: 'contenteditable',
      el: editableHost,
      readOnly: false,
      isPassword: false,
      savedRange,
      selectedText,
      hasValue: (editableHost.textContent || '').length > 0,
    };
  }

  return null;
}

/**
 * Mutate a controlled or uncontrolled `<input>` / `<textarea>` without breaking React state sync
 * or losing browser undo history when `execCommand` is supported.
 */
function replaceInputValue(
  el: HTMLInputElement | HTMLTextAreaElement,
  selStart: number | null,
  selEnd: number | null,
  replacement: string,
): void {
  el.focus({ preventScroll: true });
  if (typeof selStart === 'number' && typeof selEnd === 'number') {
    try {
      el.setSelectionRange(selStart, selEnd);
    } catch {
      /* ignore inputs that reject setSelectionRange */
    }
  }

  const before = el.value;
  let applied = false;
  try {
    applied = document.execCommand(
      replacement === '' ? 'delete' : 'insertText',
      false,
      replacement,
    );
  } catch {
    applied = false;
  }

  const expectedMutation =
    replacement.length > 0 ||
    (typeof selStart === 'number' && typeof selEnd === 'number' && selStart !== selEnd);
  if (applied && (!expectedMutation || el.value !== before)) {
    return;
  }

  const start = typeof selStart === 'number' ? selStart : before.length;
  const end = typeof selEnd === 'number' ? selEnd : before.length;
  const nextValue = `${before.slice(0, start)}${replacement}${before.slice(end)}`;
  const proto =
    el instanceof HTMLTextAreaElement
      ? HTMLTextAreaElement.prototype
      : HTMLInputElement.prototype;
  const valueSetter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
  if (valueSetter) {
    valueSetter.call(el, nextValue);
  } else {
    el.value = nextValue;
  }
  const caret = start + replacement.length;
  try {
    el.setSelectionRange(caret, caret);
  } catch {
    /* ignore */
  }
  el.dispatchEvent(new Event('input', { bubbles: true }));
}

function replaceContentEditableSelection(
  el: HTMLElement,
  savedRange: Range | null,
  replacement: string,
): void {
  el.focus({ preventScroll: true });
  const sel = window.getSelection();
  if (sel && savedRange) {
    sel.removeAllRanges();
    sel.addRange(savedRange);
  }

  let applied = false;
  try {
    applied = document.execCommand(
      replacement === '' ? 'delete' : 'insertText',
      false,
      replacement,
    );
  } catch {
    applied = false;
  }
  if (applied) return;

  if (savedRange) {
    savedRange.deleteContents();
    if (replacement) {
      const textNode = document.createTextNode(replacement);
      savedRange.insertNode(textNode);
      savedRange.setStartAfter(textNode);
      savedRange.collapse(true);
      if (sel) {
        sel.removeAllRanges();
        sel.addRange(savedRange);
      }
    }
    el.dispatchEvent(new Event('input', { bubbles: true }));
  }
}

function selectAllEditable(target: EditableTarget): void {
  if (target.kind === 'input') {
    target.el.focus({ preventScroll: true });
    target.el.select();
    return;
  }
  target.el.focus({ preventScroll: true });
  const sel = window.getSelection();
  if (!sel) return;
  const range = document.createRange();
  range.selectNodeContents(target.el);
  sel.removeAllRanges();
  sel.addRange(range);
}

function isClickOnSelection(
  e: MouseEvent,
  targetEl: Element | null,
  rawSelection: string,
): boolean {
  if (targetEl?.closest('.desktop-chrome')) return false;
  const sel = window.getSelection();
  if (!sel || sel.isCollapsed || sel.rangeCount === 0 || !rawSelection.trim()) {
    return false;
  }
  if (e.clientX === 0 && e.clientY === 0) return true;

  const pad = 8;
  const rects = sel.getRangeAt(0).getClientRects();
  for (let i = 0; i < rects.length; i++) {
    const r = rects[i];
    if (r.width === 0 && r.height === 0) continue;
    if (
      e.clientX >= r.left - pad &&
      e.clientX <= r.right + pad &&
      e.clientY >= r.top - pad &&
      e.clientY <= r.bottom + pad
    ) {
      return true;
    }
  }
  return false;
}

export function DesktopNativeContextMenu({
  enabled,
  onNotify,
}: DesktopNativeContextMenuProps) {
  const [menu, setMenu] = useState<{
    x: number;
    y: number;
    entries: ContextMenuEntry[];
  } | null>(null);

  useEffect(() => {
    if (!enabled) {
      setMenu(null);
      return;
    }

    const onContextMenu = (e: MouseEvent) => {
      const targetEl = resolveTargetElement(e.target);

      if (e.defaultPrevented) {
        if (!targetEl?.closest('[role="menu"]')) {
          setMenu(null);
        }
        return;
      }

      // Escape hatch for Chromium DevTools "Inspect" when debugging.
      if (e.altKey && e.shiftKey) {
        setMenu(null);
        return;
      }

      e.preventDefault();

      let x = e.clientX;
      let y = e.clientY;
      if (x === 0 && y === 0 && targetEl instanceof HTMLElement) {
        const rect = targetEl.getBoundingClientRect();
        x = rect.left + Math.min(24, rect.width / 2);
        y = rect.top + Math.min(24, rect.height / 2);
      }

      const editable = findEditableTarget(targetEl);
      if (editable) {
        const canCopy = !editable.isPassword && editable.selectedText.length > 0;
        const entries: ContextMenuEntry[] = [];

        if (!editable.readOnly) {
          entries.push({
            type: 'item',
            id: 'native-cut',
            label: '剪切',
            icon: <Scissors className="h-3.5 w-3.5" />,
            hint: `${MOD_KEY_LABEL}X`,
            disabled: !canCopy,
            onSelect: () => {
              if (!canCopy) return;
              void writeClipboardText(editable.selectedText).then((ok) => {
                if (!ok) {
                  onNotify?.(`请使用 ${MOD_KEY_LABEL}X 剪切`, 'error');
                  return;
                }
                if (editable.kind === 'input') {
                  replaceInputValue(editable.el, editable.selStart, editable.selEnd, '');
                } else {
                  replaceContentEditableSelection(editable.el, editable.savedRange, '');
                }
              });
            },
          });
        }

        entries.push({
          type: 'item',
          id: 'native-copy',
          label: '复制',
          icon: <Copy className="h-3.5 w-3.5" />,
          hint: `${MOD_KEY_LABEL}C`,
          disabled: !canCopy,
          onSelect: () => {
            if (!canCopy) return;
            void writeClipboardText(editable.selectedText);
          },
        });

        if (!editable.readOnly) {
          entries.push({
            type: 'item',
            id: 'native-paste',
            label: '粘贴',
            icon: <ClipboardPaste className="h-3.5 w-3.5" />,
            hint: `${MOD_KEY_LABEL}V`,
            onSelect: () => {
              void readClipboardText().then((txt) => {
                if (txt === null) {
                  onNotify?.(`请使用 ${MOD_KEY_LABEL}V 粘贴`, 'error');
                  return;
                }
                if (!txt) return;
                if (editable.kind === 'input') {
                  replaceInputValue(editable.el, editable.selStart, editable.selEnd, txt);
                } else {
                  replaceContentEditableSelection(editable.el, editable.savedRange, txt);
                }
              });
            },
          });
        }

        entries.push({ type: 'separator', id: 'native-edit-sep' });
        entries.push({
          type: 'item',
          id: 'native-select-all',
          label: '全选',
          icon: <TextSelect className="h-3.5 w-3.5" />,
          hint: `${MOD_KEY_LABEL}A`,
          disabled: !editable.hasValue,
          onSelect: () => selectAllEditable(editable),
        });

        setMenu({ x, y, entries });
        return;
      }

      const entries: ContextMenuEntry[] = [];
      const rawSelection = window.getSelection()?.toString() || '';
      if (isClickOnSelection(e, targetEl, rawSelection)) {
        entries.push({
          type: 'item',
          id: 'native-copy-selection',
          label: '复制',
          icon: <Copy className="h-3.5 w-3.5" />,
          hint: `${MOD_KEY_LABEL}C`,
          onSelect: () => {
            void writeClipboardText(rawSelection).then((ok) => {
              if (ok) {
                onNotify?.('已复制到剪贴板');
              } else {
                onNotify?.('请手动选中复制', 'error');
              }
            });
          },
        });
      }

      const linkEl = targetEl?.closest('a[href]') as HTMLAnchorElement | null;
      const rawHref = linkEl?.getAttribute('href')?.trim() || '';
      if (
        linkEl &&
        rawHref &&
        !rawHref.startsWith('#') &&
        !rawHref.toLowerCase().startsWith('javascript:')
      ) {
        if (entries.length > 0) {
          entries.push({ type: 'separator', id: 'native-link-sep' });
        }
        const resolvedHref = linkEl.href;
        entries.push({
          type: 'item',
          id: 'native-copy-link',
          label: '复制链接地址',
          icon: <Link2 className="h-3.5 w-3.5" />,
          onSelect: () => {
            void writeClipboardText(resolvedHref).then((ok) => {
              if (ok) {
                onNotify?.('已复制到剪贴板');
              } else {
                onNotify?.('请手动选中复制', 'error');
              }
            });
          },
        });
        if (/^https?:\/\//i.test(resolvedHref)) {
          entries.push({
            type: 'item',
            id: 'native-open-link',
            label: '在新窗口打开链接',
            icon: <ExternalLink className="h-3.5 w-3.5" />,
            onSelect: () => {
              window.open(resolvedHref, '_blank', 'noopener,noreferrer');
            },
          });
        }
      }

      if (entries.length > 0) {
        setMenu({ x, y, entries });
      } else {
        setMenu(null);
      }
    };

    document.addEventListener('contextmenu', onContextMenu, false);
    return () => {
      document.removeEventListener('contextmenu', onContextMenu, false);
    };
  }, [enabled, onNotify]);

  if (!enabled) return null;

  return (
    <AssetContextMenu
      open={Boolean(menu)}
      x={menu?.x ?? 0}
      y={menu?.y ?? 0}
      entries={menu?.entries ?? []}
      compact
      onClose={() => setMenu(null)}
    />
  );
}
