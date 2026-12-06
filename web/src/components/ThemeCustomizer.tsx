import { useEffect, useRef, useState } from 'react';
import { Check, Moon, Palette, Sun } from 'lucide-react';
import { Button } from './ui/button';
import { cn } from '../lib/utils';

export type ThemeColor = 'mora' | 'zinc' | 'violet' | 'green' | 'orange';
export type ThemeMode = 'light' | 'dark';

const COLOR_OPTIONS: { id: ThemeColor; label: string; swatch: string }[] = [
  { id: 'mora', label: 'Mora Blue', swatch: 'bg-[#3b6fd8]' },
  { id: 'zinc', label: 'Zinc', swatch: 'bg-zinc-900 dark:bg-zinc-100' },
  { id: 'violet', label: 'Violet', swatch: 'bg-violet-600' },
  { id: 'green', label: 'Emerald', swatch: 'bg-emerald-600' },
  { id: 'orange', label: 'Amber', swatch: 'bg-orange-500' },
];

export function useShadcnTheme() {
  const [mode, setMode] = useState<ThemeMode>(() => {
    try {
      return (localStorage.getItem('moralink.themeMode') as ThemeMode) || 'dark';
    } catch {
      return 'dark';
    }
  });
  const [color, setColor] = useState<ThemeColor>(() => {
    try {
      return (localStorage.getItem('moralink.themeColor') as ThemeColor) || 'mora';
    } catch {
      return 'mora';
    }
  });

  useEffect(() => {
    const root = document.documentElement;
    root.classList.toggle('dark', mode === 'dark');
    if (color === 'mora') {
      root.removeAttribute('data-theme');
    } else {
      root.setAttribute('data-theme', color);
    }
    const meta = document.querySelector('meta[name="theme-color"]');
    if (meta) {
      meta.setAttribute('content', mode === 'dark' ? '#121417' : '#eceef0');
    }
    try {
      localStorage.setItem('moralink.themeMode', mode);
      localStorage.setItem('moralink.themeColor', color);
    } catch {
      /* ignore */
    }
  }, [mode, color]);

  return { mode, setMode, color, setColor };
}

interface ThemeCustomizerProps {
  mode: ThemeMode;
  setMode: (m: ThemeMode) => void;
  color: ThemeColor;
  setColor: (c: ThemeColor) => void;
  compact?: boolean;
}

export function ThemeCustomizer({
  mode,
  setMode,
  color,
  setColor,
  compact = true,
}: ThemeCustomizerProps) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const onDocClick = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setOpen(false);
    };
    document.addEventListener('mousedown', onDocClick);
    window.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('mousedown', onDocClick);
      window.removeEventListener('keydown', onKeyDown);
    };
  }, [open]);

  return (
    <div ref={ref} className="relative flex items-center gap-1">
      <Button
        type="button"
        variant="ghost"
        size="icon"
        className={cn(
          'text-muted-foreground hover:text-foreground',
          compact ? 'h-7 w-7' : 'h-8 w-8',
        )}
        onClick={() => setMode(mode === 'dark' ? 'light' : 'dark')}
        title={mode === 'dark' ? '切换浅色主题' : '切换深色主题'}
      >
        {mode === 'dark' ? <Sun className="h-3.5 w-3.5" /> : <Moon className="h-3.5 w-3.5" />}
      </Button>

      <Button
        type="button"
        variant="ghost"
        size="icon"
        className={cn(
          'text-muted-foreground hover:text-foreground',
          open && 'bg-accent text-foreground',
          compact ? 'h-7 w-7' : 'h-8 w-8',
        )}
        onClick={() => setOpen((v) => !v)}
        title="外观与配色"
      >
        <Palette className="h-3.5 w-3.5" />
      </Button>

      {open && (
        <div className="absolute right-0 top-9 z-50 w-60 rounded-[10px] border border-border/90 bg-popover p-3 text-popover-foreground shadow-[0_16px_40px_-8px_rgba(0,0,0,0.58)] ring-1 ring-white/[0.08] animate-native-menu">
          <div className="mb-2 text-xs font-semibold">外观主题</div>
          <div className="space-y-2.5">
            <div className="grid grid-cols-2 gap-1.5">
              <Button
                type="button"
                size="sm"
                variant={mode === 'light' ? 'default' : 'outline'}
                className="h-7 text-xs"
                onClick={() => setMode('light')}
              >
                <Sun className="h-3 w-3" />
                浅色
              </Button>
              <Button
                type="button"
                size="sm"
                variant={mode === 'dark' ? 'default' : 'outline'}
                className="h-7 text-xs"
                onClick={() => setMode('dark')}
              >
                <Moon className="h-3 w-3" />
                深色
              </Button>
            </div>
            <div className="space-y-1">
              <div className="text-[11px] text-muted-foreground">主色调</div>
              <div className="grid grid-cols-2 gap-1.5">
                {COLOR_OPTIONS.map((opt) => (
                  <button
                    key={opt.id}
                    type="button"
                    onClick={() => setColor(opt.id)}
                    className={cn(
                      'flex items-center gap-1.5 rounded-md border px-2 py-1 text-[11px] font-medium transition-colors hover:bg-accent',
                      color === opt.id
                        ? 'border-primary bg-accent/50 text-foreground'
                        : 'border-border/70 text-muted-foreground',
                    )}
                  >
                    <span
                      className={cn(
                        'flex h-3 w-3 shrink-0 items-center justify-center rounded-full',
                        opt.swatch,
                      )}
                    >
                      {color === opt.id && (
                        <Check
                          className={cn(
                            'h-2 w-2 text-white',
                            opt.id === 'zinc' && 'dark:text-zinc-950',
                          )}
                        />
                      )}
                    </span>
                    <span className="truncate">{opt.label}</span>
                  </button>
                ))}
              </div>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
