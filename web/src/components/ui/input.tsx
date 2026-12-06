import * as React from 'react';
import { createPortal } from 'react-dom';
import { Check, ChevronDown, Eye, EyeOff } from 'lucide-react';
import { cn } from '../../lib/utils';

export interface InputProps extends React.InputHTMLAttributes<HTMLInputElement> {
  hidePasswordToggle?: boolean;
}

export const Input = React.forwardRef<HTMLInputElement, InputProps>(
  ({ className, type, hidePasswordToggle, ...props }, ref) => {
    const [revealed, setRevealed] = React.useState(false);
    const isPassword = type === 'password' && !hidePasswordToggle;
    const baseClasses =
      'flex h-8 w-full rounded-[6px] border border-border/80 bg-muted/55 px-2.5 py-1 text-[13px] text-foreground transition-[border-color,background-color,box-shadow] duration-150 dark:border-white/[0.09] dark:bg-white/[0.06] hover:border-border dark:hover:border-white/[0.15] file:border-0 file:bg-transparent file:text-xs file:font-medium placeholder:text-muted-foreground/65 focus-visible:border-primary/70 focus-visible:bg-background focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/20 dark:focus-visible:bg-white/[0.09] disabled:cursor-not-allowed disabled:opacity-45';

    if (!isPassword) {
      return <input type={type} ref={ref} className={cn(baseClasses, className)} {...props} />;
    }

    return (
      <div className="relative w-full">
        <input
          type={revealed ? 'text' : 'password'}
          ref={ref}
          className={cn(baseClasses, 'pr-8', className)}
          {...props}
        />
        <button
          type="button"
          tabIndex={-1}
          disabled={props.disabled}
          aria-label={revealed ? '隐藏密码' : '显示密码'}
          title={revealed ? '隐藏密码' : '显示密码'}
          onClick={() => setRevealed((v) => !v)}
          className="absolute right-2 top-1/2 -translate-y-1/2 text-muted-foreground transition-colors hover:text-foreground disabled:pointer-events-none disabled:opacity-40"
        >
          {revealed ? <EyeOff className="h-3.5 w-3.5" /> : <Eye className="h-3.5 w-3.5" />}
        </button>
      </div>
    );
  },
);
Input.displayName = 'Input';

type SelectEntry =
  | { type: 'group'; key: string; label: string }
  | {
      type: 'option';
      key: string;
      value: string;
      label: React.ReactNode;
      text: string;
      disabled: boolean;
    };

function extractPlainText(node: React.ReactNode): string {
  if (node == null || typeof node === 'boolean') return '';
  if (typeof node === 'string' || typeof node === 'number') return String(node);
  if (Array.isArray(node)) return node.map(extractPlainText).join('');
  if (React.isValidElement(node)) {
    const props = node.props as { children?: React.ReactNode };
    return extractPlainText(props.children);
  }
  return '';
}

function parseSelectChildren(children: React.ReactNode): SelectEntry[] {
  const entries: SelectEntry[] = [];
  let seq = 0;

  const visit = (nodes: React.ReactNode, groupDisabled = false) => {
    React.Children.forEach(nodes, (child) => {
      if (child == null || typeof child === 'boolean') return;
      if (Array.isArray(child)) {
        visit(child, groupDisabled);
        return;
      }
      if (!React.isValidElement(child)) return;

      if (child.type === React.Fragment) {
        const props = child.props as { children?: React.ReactNode };
        visit(props.children, groupDisabled);
        return;
      }

      if (child.type === 'optgroup') {
        const props = child.props as React.OptgroupHTMLAttributes<HTMLOptGroupElement> & {
          children?: React.ReactNode;
        };
        entries.push({
          type: 'group',
          key: `g-${seq++}-${props.label ?? ''}`,
          label: props.label ?? '',
        });
        visit(props.children, Boolean(groupDisabled || props.disabled));
        return;
      }

      if (child.type === 'option') {
        const props = child.props as React.OptionHTMLAttributes<HTMLOptionElement> & {
          children?: React.ReactNode;
        };
        const text = extractPlainText(props.children).trim();
        const value = props.value !== undefined ? String(props.value) : text;
        entries.push({
          type: 'option',
          key: `o-${seq++}-${value}`,
          value,
          label: props.children ?? value,
          text: text || value,
          disabled: Boolean(groupDisabled || props.disabled),
        });
      }
    });
  };

  visit(children);
  return entries;
}

interface MenuCoords {
  left: number;
  top?: number;
  bottom?: number;
  minWidth: number;
  maxWidth: number;
  maxHeight: number;
  placement: 'bottom' | 'top';
}

export const Select = React.forwardRef<
  HTMLSelectElement,
  React.SelectHTMLAttributes<HTMLSelectElement>
>(
  (
    {
      className,
      children,
      value,
      defaultValue,
      onChange,
      disabled,
      id,
      name,
      title,
      'aria-label': ariaLabel,
      'aria-labelledby': ariaLabelledBy,
      'aria-describedby': ariaDescribedBy,
      tabIndex,
      autoFocus,
      style,
    },
    _ref,
  ) => {
    const entries = React.useMemo(() => parseSelectChildren(children), [children]);
    const options = React.useMemo(
      () => entries.filter((e): e is Extract<SelectEntry, { type: 'option' }> => e.type === 'option'),
      [entries],
    );

    const isControlled = value !== undefined;
    const [uncontrolledValue, setUncontrolledValue] = React.useState<string>(() => {
      if (defaultValue !== undefined) return String(defaultValue);
      return options.find((o) => !o.disabled)?.value ?? options[0]?.value ?? '';
    });

    const currentValue = isControlled ? String(value ?? '') : uncontrolledValue;
    const selectedOption = React.useMemo(
      () => options.find((o) => o.value === currentValue),
      [options, currentValue],
    );
    const displayLabel = selectedOption
      ? selectedOption.label
      : currentValue
        ? currentValue
        : options[0]?.label ?? '';
    const displayText = selectedOption ? selectedOption.text : currentValue || options[0]?.text || '';

    const [open, setOpen] = React.useState(false);
    const [coords, setCoords] = React.useState<MenuCoords | null>(null);
    const [highlightedIdx, setHighlightedIdx] = React.useState<number>(-1);

    const triggerRef = React.useRef<HTMLButtonElement | null>(null);
    const menuRef = React.useRef<HTMLDivElement | null>(null);
    const optionRefs = React.useRef<Map<number, HTMLButtonElement | null>>(new Map());
    const typeaheadRef = React.useRef<{ buf: string; ts: number }>({ buf: '', ts: 0 });

    const computeCoords = React.useCallback(() => {
      const el = triggerRef.current;
      if (!el) return null;
      const rect = el.getBoundingClientRect();
      const vw = window.innerWidth;
      const vh = window.innerHeight;
      const margin = 8;
      const gap = 4;

      const minWidth = Math.max(Math.round(rect.width), 132);
      const maxWidth = Math.min(Math.max(Math.round(rect.width * 1.65), 260), vw - margin * 2);
      const estimatedHeight = Math.min(288, Math.max(44, entries.length * 30 + 12));

      const spaceBelow = vh - rect.bottom - margin - gap;
      const spaceAbove = rect.top - margin - gap;
      const openAbove = spaceBelow < Math.min(200, estimatedHeight) && spaceAbove > spaceBelow;

      const left = Math.max(margin, Math.min(rect.left, vw - minWidth - margin));

      if (openAbove) {
        return {
          left,
          bottom: vh - rect.top + gap,
          minWidth,
          maxWidth,
          maxHeight: Math.max(120, Math.min(288, spaceAbove)),
          placement: 'top' as const,
        };
      }
      return {
        left,
        top: rect.bottom + gap,
        minWidth,
        maxWidth,
        maxHeight: Math.max(120, Math.min(288, spaceBelow)),
        placement: 'bottom' as const,
      };
    }, [entries.length]);

    const openMenu = React.useCallback(
      (preferredIdx?: number) => {
        if (disabled || options.length === 0) return;
        const nextCoords = computeCoords();
        if (!nextCoords) return;
        setCoords(nextCoords);
        const selIdx =
          preferredIdx !== undefined
            ? preferredIdx
            : options.findIndex((o) => o.value === currentValue && !o.disabled);
        const fallbackIdx = options.findIndex((o) => !o.disabled);
        setHighlightedIdx(selIdx >= 0 ? selIdx : fallbackIdx);
        setOpen(true);
      },
      [computeCoords, currentValue, disabled, options],
    );

    const closeMenu = React.useCallback((refocusTrigger = false) => {
      setOpen(false);
      if (refocusTrigger) {
        window.requestAnimationFrame(() => triggerRef.current?.focus());
      }
    }, []);

    const selectOption = React.useCallback(
      (opt: Extract<SelectEntry, { type: 'option' }>) => {
        if (opt.disabled) return;
        const nextValue = opt.value;
        if (!isControlled) {
          setUncontrolledValue(nextValue);
        }
        closeMenu(true);
        if (onChange && nextValue !== currentValue) {
          const syntheticEvent = {
            target: { value: nextValue, name: name ?? '', id: id ?? '' },
            currentTarget: { value: nextValue, name: name ?? '', id: id ?? '' },
            preventDefault() {},
            stopPropagation() {},
          } as unknown as React.ChangeEvent<HTMLSelectElement>;
          onChange(syntheticEvent);
        }
      },
      [closeMenu, currentValue, id, isControlled, name, onChange],
    );

    const moveHighlight = React.useCallback(
      (delta: 1 | -1) => {
        if (options.length === 0) return;
        let idx = highlightedIdx;
        for (let step = 0; step < options.length; step++) {
          idx = (idx + delta + options.length) % options.length;
          if (!options[idx].disabled) {
            setHighlightedIdx(idx);
            return;
          }
        }
      },
      [highlightedIdx, options],
    );

    // Keep highlighted item scrolled into view
    React.useEffect(() => {
      if (!open || highlightedIdx < 0) return;
      const btn = optionRefs.current.get(highlightedIdx);
      btn?.scrollIntoView({ block: 'nearest' });
    }, [open, highlightedIdx]);

    // Stop native mousedown bubbling out of the Portal menu so parent popovers don't dismiss
    React.useEffect(() => {
      if (!open) return;
      const menuEl = menuRef.current;
      if (!menuEl) return;
      const stopBubble = (e: MouseEvent) => {
        e.stopPropagation();
      };
      menuEl.addEventListener('mousedown', stopBubble);
      return () => menuEl.removeEventListener('mousedown', stopBubble);
    }, [open]);

    // Global dismiss + keyboard handling while open (capture phase so Escape closes ONLY the Select, not parent Dialog)
    React.useEffect(() => {
      if (!open) return;

      const onPointerDown = (e: MouseEvent) => {
        const target = e.target as Node | null;
        if (!target) return;
        if (triggerRef.current?.contains(target) || menuRef.current?.contains(target)) {
          return;
        }
        closeMenu(false);
      };

      const onKeyDown = (e: KeyboardEvent) => {
        if (e.key === 'Escape') {
          e.preventDefault();
          e.stopPropagation();
          e.stopImmediatePropagation();
          closeMenu(true);
          return;
        }
        if (e.key === 'ArrowDown') {
          e.preventDefault();
          e.stopPropagation();
          moveHighlight(1);
          return;
        }
        if (e.key === 'ArrowUp') {
          e.preventDefault();
          e.stopPropagation();
          moveHighlight(-1);
          return;
        }
        if (e.key === 'Home') {
          e.preventDefault();
          const first = options.findIndex((o) => !o.disabled);
          if (first >= 0) setHighlightedIdx(first);
          return;
        }
        if (e.key === 'End') {
          e.preventDefault();
          for (let i = options.length - 1; i >= 0; i--) {
            if (!options[i].disabled) {
              setHighlightedIdx(i);
              break;
            }
          }
          return;
        }
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault();
          e.stopPropagation();
          const picked = options[highlightedIdx];
          if (picked && !picked.disabled) {
            selectOption(picked);
          }
          return;
        }
        if (e.key === 'Tab') {
          closeMenu(false);
          return;
        }
        if (e.key.length === 1 && !e.ctrlKey && !e.metaKey && !e.altKey) {
          const now = Date.now();
          const buf =
            now - typeaheadRef.current.ts < 550
              ? typeaheadRef.current.buf + e.key.toLowerCase()
              : e.key.toLowerCase();
          typeaheadRef.current = { buf, ts: now };
          const found = options.findIndex(
            (o) => !o.disabled && o.text.toLowerCase().startsWith(buf),
          );
          if (found >= 0) {
            setHighlightedIdx(found);
          }
        }
      };

      const onScrollOrResize = (e: Event) => {
        if (e.type === 'scroll' && menuRef.current && menuRef.current.contains(e.target as Node)) {
          return;
        }
        closeMenu(false);
      };

      document.addEventListener('mousedown', onPointerDown, true);
      window.addEventListener('keydown', onKeyDown, true);
      window.addEventListener('resize', onScrollOrResize);
      window.addEventListener('scroll', onScrollOrResize, true);
      return () => {
        document.removeEventListener('mousedown', onPointerDown, true);
        window.removeEventListener('keydown', onKeyDown, true);
        window.removeEventListener('resize', onScrollOrResize);
        window.removeEventListener('scroll', onScrollOrResize, true);
      };
    }, [open, closeMenu, highlightedIdx, moveHighlight, options, selectOption]);

    const handleTriggerKeyDown = (e: React.KeyboardEvent<HTMLButtonElement>) => {
      if (disabled) return;
      if (open) return;
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp' || e.key === 'Enter' || e.key === ' ') {
        e.preventDefault();
        openMenu();
      }
    };

    let optionCursor = -1;

    return (
      <>
        <button
          ref={triggerRef}
          type="button"
          id={id}
          disabled={disabled}
          tabIndex={tabIndex}
          autoFocus={autoFocus}
          title={title ?? displayText}
          aria-label={ariaLabel}
          aria-labelledby={ariaLabelledBy}
          aria-describedby={ariaDescribedBy}
          aria-haspopup="listbox"
          aria-expanded={open}
          role="combobox"
          style={style}
          onClick={() => (open ? closeMenu(false) : openMenu())}
          onKeyDown={handleTriggerKeyDown}
          className={cn(
            'inline-flex h-8 w-full cursor-default select-none items-center justify-between gap-1.5 rounded-[6px] border border-border/80 bg-muted/55 px-2.5 text-left text-[13px] text-foreground transition-[border-color,background-color,box-shadow] duration-150 dark:border-white/[0.09] dark:bg-white/[0.06] hover:border-border hover:bg-muted/80 dark:hover:border-white/[0.16] dark:hover:bg-white/[0.09] focus-visible:border-primary/70 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/20 disabled:cursor-not-allowed disabled:opacity-45',
            open && 'border-primary/70 ring-2 ring-primary/20',
            className,
          )}
        >
          <span className="min-w-0 flex-1 truncate">{displayLabel}</span>
          <ChevronDown
            className={cn(
              'h-3.5 w-3.5 shrink-0 text-muted-foreground/80 transition-transform duration-150',
              open && 'rotate-180 text-foreground',
            )}
          />
        </button>

        {open &&
          coords &&
          typeof document !== 'undefined' &&
          createPortal(
            <div
              ref={menuRef}
              role="listbox"
              data-native-select-menu="true"
              style={{
                left: coords.left,
                top: coords.top,
                bottom: coords.bottom,
                minWidth: coords.minWidth,
                maxWidth: coords.maxWidth,
                maxHeight: coords.maxHeight,
              }}
              className={cn(
                'fixed z-[120] overflow-y-auto rounded-[8px] border border-border/90 bg-popover p-1 text-popover-foreground shadow-[0_16px_40px_-8px_rgba(0,0,0,0.58)] ring-1 ring-white/[0.08] animate-native-menu',
                coords.placement === 'top' ? 'origin-bottom' : 'origin-top',
              )}
            >
              {entries.map((entry) => {
                if (entry.type === 'group') {
                  return (
                    <div
                      key={entry.key}
                      className="select-none px-2.5 pb-1 pt-2 text-[10px] font-semibold uppercase tracking-wider text-muted-foreground/75 first:pt-1"
                    >
                      {entry.label}
                    </div>
                  );
                }

                optionCursor += 1;
                const idx = optionCursor;
                const isSelected = entry.value === currentValue;
                const isHighlighted = idx === highlightedIdx;

                return (
                  <button
                    key={entry.key}
                    ref={(el) => {
                      if (el) optionRefs.current.set(idx, el);
                      else optionRefs.current.delete(idx);
                    }}
                    type="button"
                    role="option"
                    aria-selected={isSelected}
                    disabled={entry.disabled}
                    onMouseEnter={() => {
                      if (!entry.disabled) setHighlightedIdx(idx);
                    }}
                    onMouseDown={(e) => {
                      // Prevent trigger blur before click fires
                      e.preventDefault();
                    }}
                    onClick={() => selectOption(entry)}
                    className={cn(
                      'flex w-full cursor-default select-none items-center justify-between gap-2 rounded-[5px] px-2 py-1.5 text-left text-[12.5px] leading-snug transition-colors duration-75',
                      entry.disabled
                        ? 'pointer-events-none opacity-40'
                        : isHighlighted
                          ? 'bg-accent text-accent-foreground'
                          : 'text-popover-foreground/90',
                      isSelected && 'font-medium text-foreground',
                    )}
                  >
                    <span className="min-w-0 flex-1 truncate">{entry.label}</span>
                    {isSelected && <Check className="h-3.5 w-3.5 shrink-0 text-primary" />}
                  </button>
                );
              })}
            </div>,
            document.body,
          )}
      </>
    );
  },
);
Select.displayName = 'Select';

export const Label = React.forwardRef<
  HTMLLabelElement,
  React.LabelHTMLAttributes<HTMLLabelElement>
>(({ className, ...props }, ref) => (
  <label
    ref={ref}
    className={cn(
      'cursor-default select-none text-xs font-medium leading-none text-foreground/85 peer-disabled:cursor-not-allowed peer-disabled:opacity-60',
      className,
    )}
    {...props}
  />
));
Label.displayName = 'Label';
