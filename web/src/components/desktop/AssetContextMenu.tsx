import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { Check, ChevronRight } from 'lucide-react';
import { cn } from '../../lib/utils';

export type ContextMenuEntry =
  | {
      type: 'header';
      id?: string;
      label: string;
      subtitle?: string;
    }
  | {
      type: 'separator';
      id?: string;
    }
  | {
      type: 'item';
      id: string;
      label: string;
      /** Stable semantic selector id (renders as data-testid="menu-<id>"). */
      testId?: string;
      icon?: ReactNode;
      hint?: string;
      checked?: boolean;
      dotClass?: string;
      danger?: boolean;
      disabled?: boolean;
      onSelect: () => void;
    }
  | {
      type: 'submenu';
      id: string;
      label: string;
      /** Stable semantic selector id (renders as data-testid="menu-<id>"). */
      testId?: string;
      icon?: ReactNode;
      hint?: string;
      disabled?: boolean;
      items: ContextMenuEntry[];
    };

interface AssetContextMenuProps {
  open: boolean;
  x: number;
  y: number;
  entries: ContextMenuEntry[];
  compact?: boolean;
  onClose: () => void;
}

const VIEWPORT_PADDING = 8;

export function AssetContextMenu({
  open,
  x,
  y,
  entries,
  compact = false,
  onClose,
}: AssetContextMenuProps) {
  const menuRef = useRef<HTMLDivElement>(null);
  const submenuRef = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ left: number; top: number }>({ left: x, top: y });
  const [openSubId, setOpenSubId] = useState<string | null>(null);
  const [subAnchorRect, setSubAnchorRect] = useState<DOMRect | null>(null);
  const [subPos, setSubPos] = useState<{ left: number; top: number } | null>(null);

  useEffect(() => {
    setOpenSubId(null);
    setSubAnchorRect(null);
    setSubPos(null);
  }, [open, x, y]);

  useLayoutEffect(() => {
    if (!open || !menuRef.current) return;
    const rect = menuRef.current.getBoundingClientRect();
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    const left = Math.max(
      VIEWPORT_PADDING,
      Math.min(x, vw - rect.width - VIEWPORT_PADDING),
    );
    const top = Math.max(
      VIEWPORT_PADDING,
      Math.min(y, vh - rect.height - VIEWPORT_PADDING),
    );
    setPos({ left, top });
  }, [open, x, y, entries.length]);

  useLayoutEffect(() => {
    if (!open || !openSubId || !subAnchorRect || !submenuRef.current) {
      setSubPos(null);
      return;
    }
    const subRect = submenuRef.current.getBoundingClientRect();
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    const fitsRight = subAnchorRect.right + 4 + subRect.width <= vw - VIEWPORT_PADDING;
    const left = fitsRight
      ? subAnchorRect.right + 2
      : Math.max(VIEWPORT_PADDING, subAnchorRect.left - subRect.width - 2);
    const top = Math.max(
      VIEWPORT_PADDING,
      Math.min(subAnchorRect.top - 4, vh - subRect.height - VIEWPORT_PADDING),
    );
    setSubPos({ left, top });
  }, [open, openSubId, subAnchorRect]);

  useEffect(() => {
    if (!open) return;
    const handleMouseDown = (e: MouseEvent) => {
      const target = e.target as Node | null;
      if (
        (menuRef.current && target && menuRef.current.contains(target)) ||
        (submenuRef.current && target && submenuRef.current.contains(target))
      ) {
        return;
      }
      onClose();
    };
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        onClose();
      }
    };
    const handleScroll = (e: Event) => {
      const target = e.target as Node | null;
      if (
        (menuRef.current && target && menuRef.current.contains(target)) ||
        (submenuRef.current && target && submenuRef.current.contains(target))
      ) {
        return;
      }
      onClose();
    };
    const handleWindowChange = () => onClose();

    document.addEventListener('mousedown', handleMouseDown, true);
    document.addEventListener('keydown', handleKeyDown, true);
    document.addEventListener('scroll', handleScroll, true);
    window.addEventListener('resize', handleWindowChange);
    window.addEventListener('blur', handleWindowChange);
    return () => {
      document.removeEventListener('mousedown', handleMouseDown, true);
      document.removeEventListener('keydown', handleKeyDown, true);
      document.removeEventListener('scroll', handleScroll, true);
      window.removeEventListener('resize', handleWindowChange);
      window.removeEventListener('blur', handleWindowChange);
    };
  }, [open, onClose]);

  if (!open || entries.length === 0) return null;

  const activeSubEntry = openSubId
    ? entries.find(
        (e): e is Extract<ContextMenuEntry, { type: 'submenu' }> =>
          e.type === 'submenu' && e.id === openSubId,
      )
    : undefined;

  const renderEntry = (entry: ContextMenuEntry, idx: number, isSub = false) => {
    if (entry.type === 'separator') {
      return (
        <div
          key={entry.id || `sep-${idx}`}
          className="my-1 h-px bg-border/75"
          role="separator"
        />
      );
    }
    if (entry.type === 'header') {
      return (
        <div
          key={entry.id || `hdr-${idx}`}
          className="px-2.5 py-1.5 select-none"
        >
          <div className="truncate text-[11px] font-semibold text-foreground">
            {entry.label}
          </div>
          {entry.subtitle && (
            <div className="truncate font-mono text-[10px] text-muted-foreground">
              {entry.subtitle}
            </div>
          )}
        </div>
      );
    }
    if (entry.type === 'submenu') {
      const isOpen = openSubId === entry.id;
      return (
        <button
          key={entry.id}
          type="button"
          role="menuitem"
          aria-haspopup="menu"
          aria-expanded={isOpen}
          aria-label={entry.label}
          data-testid={entry.testId ? `menu-${entry.testId}` : `menu-${entry.id}`}
          disabled={entry.disabled}
          onMouseDown={(e) => e.preventDefault()}
          onMouseEnter={(e) => {
            if (entry.disabled) return;
            setOpenSubId(entry.id);
            setSubAnchorRect(e.currentTarget.getBoundingClientRect());
          }}
          onClick={(e) => {
            e.stopPropagation();
            if (entry.disabled) return;
            setOpenSubId(entry.id);
            setSubAnchorRect(e.currentTarget.getBoundingClientRect());
          }}
          className={cn(
            'flex w-full items-center gap-2 rounded-md px-2.5 py-1.5 text-left text-xs transition-colors',
            entry.disabled
              ? 'cursor-not-allowed opacity-45'
              : isOpen
                ? 'bg-accent text-accent-foreground'
                : 'text-popover-foreground hover:bg-accent hover:text-accent-foreground',
          )}
        >
          <span className="flex h-3.5 w-3.5 shrink-0 items-center justify-center text-muted-foreground">
            {entry.icon}
          </span>
          <span className="min-w-0 flex-1 truncate">{entry.label}</span>
          {entry.hint && (
            <span className="shrink-0 font-mono text-[10px] text-muted-foreground">
              {entry.hint}
            </span>
          )}
          <ChevronRight className="h-3.5 w-3.5 shrink-0 text-muted-foreground/80" />
        </button>
      );
    }

    return (
      <button
        key={entry.id}
        type="button"
        role="menuitem"
        aria-label={entry.label}
        data-testid={entry.testId ? `menu-${entry.testId}` : `menu-${entry.id}`}
        disabled={entry.disabled}
        onMouseDown={(e) => e.preventDefault()}
        onMouseEnter={() => {
          if (!isSub && openSubId) {
            setOpenSubId(null);
            setSubAnchorRect(null);
          }
        }}
        onClick={(e) => {
          e.stopPropagation();
          if (entry.disabled) return;
          onClose();
          entry.onSelect();
        }}
        className={cn(
          'flex w-full items-center gap-2 rounded-md px-2.5 py-1.5 text-left text-xs transition-colors',
          entry.disabled
            ? 'cursor-not-allowed opacity-45'
            : entry.danger
              ? 'text-destructive hover:bg-destructive/12 hover:text-destructive'
              : 'text-popover-foreground hover:bg-accent hover:text-accent-foreground',
        )}
      >
        <span className="flex h-3.5 w-3.5 shrink-0 items-center justify-center">
          {entry.checked !== undefined ? (
            entry.checked ? (
              <Check className="h-3.5 w-3.5 text-primary" />
            ) : entry.dotClass ? (
              <span className={cn('h-2 w-2 rounded-full opacity-80', entry.dotClass)} />
            ) : null
          ) : entry.dotClass ? (
            <span className={cn('h-2 w-2 rounded-full', entry.dotClass)} />
          ) : (
            <span className={cn(entry.danger ? 'text-destructive' : 'text-muted-foreground')}>
              {entry.icon}
            </span>
          )}
        </span>
        <span className="min-w-0 flex-1 truncate">{entry.label}</span>
        {entry.hint && (
          <span
            className={cn(
              'shrink-0 font-mono text-[10px]',
              entry.danger ? 'text-destructive/75' : 'text-muted-foreground',
            )}
          >
            {entry.hint}
          </span>
        )}
      </button>
    );
  };

  return createPortal(
    <>
      <div
        ref={menuRef}
        role="menu"
        onContextMenu={(e) => {
          e.preventDefault();
          e.stopPropagation();
        }}
        style={{ left: pos.left, top: pos.top }}
        className={cn(
          'fixed z-[120] max-h-[82vh] cursor-default select-none overflow-y-auto rounded-[9px] border border-border/90 bg-popover/98 p-1 text-popover-foreground shadow-[0_16px_40px_-8px_rgba(0,0,0,0.58)] ring-1 ring-black/10 backdrop-blur-md animate-native-menu dark:ring-white/[0.08]',
          compact ? 'min-w-[172px] max-w-[240px]' : 'min-w-[216px] max-w-[288px]',
        )}
      >
        {entries.map((entry, idx) => renderEntry(entry, idx, false))}
      </div>
      {activeSubEntry && (
        <div
          ref={submenuRef}
          role="menu"
          onContextMenu={(e) => {
            e.preventDefault();
            e.stopPropagation();
          }}
          style={{
            left: subPos ? subPos.left : -9999,
            top: subPos ? subPos.top : -9999,
          }}
          className="fixed z-[121] max-h-[72vh] min-w-[208px] max-w-[272px] cursor-default select-none overflow-y-auto rounded-[9px] border border-border/90 bg-popover/98 p-1 text-popover-foreground shadow-[0_16px_40px_-8px_rgba(0,0,0,0.58)] ring-1 ring-black/10 backdrop-blur-md animate-native-menu dark:ring-white/[0.08]"
        >
          {activeSubEntry.items.map((sub, idx) => renderEntry(sub, idx, true))}
        </div>
      )}
    </>,
    document.body,
  );
}
