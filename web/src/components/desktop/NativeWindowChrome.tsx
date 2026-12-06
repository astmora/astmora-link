import type { MouseEvent } from 'react';
import { ThemeCustomizer, type ThemeColor, type ThemeMode } from '../ThemeCustomizer';
import { BrandLogo } from '../ui/brand-logo';
import { cn } from '../../lib/utils';
import {
  closeNativeWindow,
  handleTitleBarMouseDown,
  minimizeNativeWindow,
  startNativeWindowResize,
  toggleNativeWindowMaximize,
  useNativeWindowState,
} from '../../lib/windowChrome';

export function NativeWindowControls() {
  const { frameless, maximized, focused } = useNativeWindowState();
  if (!frameless) return null;

  return (
    <div
      data-no-drag="true"
      className={cn(
        'flex h-full shrink-0 items-stretch select-none transition-opacity duration-150',
        !focused && 'opacity-70',
      )}
    >
      <button
        type="button"
        onClick={() => minimizeNativeWindow()}
        aria-label="最小化"
        title="最小化"
        className="flex h-full w-[44px] cursor-default items-center justify-center text-muted-foreground transition-colors hover:bg-foreground/[0.08] hover:text-foreground active:bg-foreground/[0.12]"
      >
        <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
          <path d="M1.5 5H8.5" stroke="currentColor" strokeWidth="1" />
        </svg>
      </button>
      <button
        type="button"
        onClick={() => toggleNativeWindowMaximize()}
        aria-label={maximized ? '向下还原' : '最大化'}
        title={maximized ? '向下还原' : '最大化'}
        className="flex h-full w-[44px] cursor-default items-center justify-center text-muted-foreground transition-colors hover:bg-foreground/[0.08] hover:text-foreground active:bg-foreground/[0.12]"
      >
        {maximized ? (
          <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
            <path
              d="M3 2.5V1.5H8.5V7H7.5M1.5 3H7V8.5H1.5Z"
              fill="none"
              stroke="currentColor"
              strokeWidth="1"
            />
          </svg>
        ) : (
          <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
            <rect
              x="1.5"
              y="1.5"
              width="7"
              height="7"
              fill="none"
              stroke="currentColor"
              strokeWidth="1"
            />
          </svg>
        )}
      </button>
      <button
        type="button"
        onClick={() => closeNativeWindow()}
        aria-label="关闭窗口"
        title="关闭"
        className="flex h-full w-[46px] cursor-default items-center justify-center text-muted-foreground transition-colors hover:bg-[#e81123] hover:text-white active:bg-[#c40f1d] active:text-white"
      >
        <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
          <path d="M1.5 1.5L8.5 8.5M8.5 1.5L1.5 8.5" stroke="currentColor" strokeWidth="1.05" />
        </svg>
      </button>
    </div>
  );
}

/**
 * Invisible 3px top resize strip for frameless Windows WebView2 shell (only active when not maximized).
 */
export function NativeTopResizeStrip() {
  const { frameless, maximized } = useNativeWindowState();
  if (!frameless || maximized) return null;

  const begin = (dir: 'n' | 'nw' | 'ne') => (e: MouseEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.preventDefault();
    e.stopPropagation();
    startNativeWindowResize(dir);
  };

  return (
    <div
      data-no-drag="true"
      className="fixed inset-x-0 top-0 z-[70] flex h-[3px] select-none"
      aria-hidden="true"
    >
      <div className="h-full w-[10px] shrink-0 cursor-nwse-resize" onMouseDown={begin('nw')} />
      <div className="h-full flex-1 cursor-ns-resize" onMouseDown={begin('n')} />
      <div className="h-full w-[10px] shrink-0 cursor-nesw-resize" onMouseDown={begin('ne')} />
    </div>
  );
}

interface MinimalFramelessTitleBarProps {
  subtitle?: string;
  theme: {
    mode: ThemeMode;
    setMode: (m: ThemeMode) => void;
    color: ThemeColor;
    setColor: (c: ThemeColor) => void;
  };
}

export function MinimalFramelessTitleBar({ subtitle, theme }: MinimalFramelessTitleBarProps) {
  const { frameless, focused } = useNativeWindowState();
  if (!frameless) return null;

  return (
    <header
      onMouseDown={handleTitleBarMouseDown}
      className="desktop-chrome flex h-[36px] shrink-0 select-none items-center justify-between border-b border-border/80 bg-chrome pl-3"
    >
      <div
        className={cn(
          'flex items-center gap-2 transition-opacity duration-150',
          !focused && 'opacity-70',
        )}
      >
        <BrandLogo size={17} />
        <span className="text-[12.5px] font-semibold tracking-tight text-foreground">
          MoraLink
        </span>
        {subtitle && (
          <span className="rounded border border-border/70 bg-background/50 px-1.5 py-0 font-mono text-[10px] text-muted-foreground">
            {subtitle}
          </span>
        )}
      </div>

      <div className="h-full min-w-[24px] flex-1" />

      <div className="flex h-full shrink-0 items-center gap-1">
        <div data-no-drag="true" className="pr-1">
          <ThemeCustomizer {...theme} compact />
        </div>
        <NativeWindowControls />
      </div>
    </header>
  );
}
