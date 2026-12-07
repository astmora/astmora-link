import * as React from 'react';
import { createPortal } from 'react-dom';
import { X } from 'lucide-react';
import { cn } from '../../lib/utils';

interface DialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  description?: string;
  testId?: string;
  children: React.ReactNode;
  className?: string;
}

export function Dialog({
  open,
  onOpenChange,
  title,
  description,
  testId,
  children,
  className,
}: DialogProps) {
  const mouseDownOnBackdropRef = React.useRef(false);

  React.useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onOpenChange(false);
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [open, onOpenChange]);

  if (!open || typeof document === 'undefined') return null;

  return createPortal(
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/58 p-4 backdrop-blur-[3px] animate-native-backdrop"
      onMouseDown={(e) => {
        mouseDownOnBackdropRef.current = e.target === e.currentTarget;
      }}
      onClick={(e) => {
        if (mouseDownOnBackdropRef.current && e.target === e.currentTarget) {
          onOpenChange(false);
        }
        mouseDownOnBackdropRef.current = false;
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label={title}
        data-testid={testId}
        className={cn(
          'relative z-50 flex max-h-[88dvh] w-full max-w-lg flex-col overflow-hidden rounded-[12px] border border-border/85 bg-popover text-popover-foreground shadow-[0_24px_64px_-12px_rgba(0,0,0,0.62)] ring-1 ring-white/[0.07] animate-native-dialog',
          className,
        )}
      >
        <div className="flex shrink-0 items-start justify-between gap-4 border-b border-border/60 px-5 py-3.5">
          <div className="min-w-0 space-y-0.5">
            <h2 className="truncate text-[15px] font-semibold leading-snug tracking-tight text-foreground">
              {title}
            </h2>
            {description && (
              <p className="text-xs leading-relaxed text-muted-foreground">{description}</p>
            )}
          </div>
          <button
            type="button"
            onClick={() => onOpenChange(false)}
            className="inline-flex h-7 w-7 shrink-0 cursor-default items-center justify-center rounded-full bg-muted/60 text-muted-foreground transition-colors hover:bg-accent hover:text-foreground dark:bg-white/[0.08] dark:hover:bg-white/[0.15]"
            aria-label="关闭"
            title="关闭 (Esc)"
          >
            <X className="h-3.5 w-3.5" />
          </button>
        </div>
        <div className="min-h-0 flex-1 overflow-y-auto px-5 py-4">{children}</div>
      </div>
    </div>,
    document.body,
  );
}
