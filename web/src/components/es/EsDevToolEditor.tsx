import * as React from 'react';
import { Play } from 'lucide-react';
import { cn } from '../../lib/utils';
import type { DevToolBlock } from './types';

interface EsDevToolEditorProps {
  value: string;
  onChange: (next: string) => void;
  onCursorChange: (offset: number) => void;
  blocks: DevToolBlock[];
  activeBlock: DevToolBlock | null;
  onExecuteBlock: (block: DevToolBlock) => void;
  onFormatActiveBlock: () => void;
  disabled?: boolean;
  className?: string;
}

function escapeHtml(raw: string): string {
  return raw.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
}

function methodColorClass(method: string): string {
  switch (method.toUpperCase()) {
    case 'GET':
    case 'HEAD':
    case 'OPTIONS':
      return 'font-semibold text-emerald-600 dark:text-emerald-400';
    case 'POST':
      return 'font-semibold text-sky-600 dark:text-sky-400';
    case 'PUT':
      return 'font-semibold text-amber-600 dark:text-amber-400';
    case 'DELETE':
      return 'font-semibold text-rose-600 dark:text-rose-400';
    default:
      return 'font-semibold text-foreground';
  }
}

function highlightJsonBodyLine(line: string): string {
  const tokenRe =
    /("(?:\\.|[^"\\])*")(\s*:)?|\b(true|false)\b|\bnull\b|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?/g;
  let out = '';
  let last = 0;
  let m: RegExpExecArray | null;
  while ((m = tokenRe.exec(line)) !== null) {
    if (m.index > last) {
      out += escapeHtml(line.slice(last, m.index));
    }
    const [full, strTok, colonPart, boolTok] = m;
    if (strTok !== undefined) {
      if (colonPart) {
        out += `<span class="text-sky-600 dark:text-sky-400">${escapeHtml(strTok)}</span>${escapeHtml(colonPart)}`;
      } else {
        out += `<span class="text-emerald-600 dark:text-emerald-400">${escapeHtml(strTok)}</span>`;
      }
    } else if (boolTok !== undefined) {
      out += `<span class="font-medium text-violet-600 dark:text-violet-400">${escapeHtml(full)}</span>`;
    } else if (full === 'null') {
      out += `<span class="italic text-rose-500 dark:text-rose-400">${escapeHtml(full)}</span>`;
    } else {
      out += `<span class="text-amber-600 dark:text-amber-400">${escapeHtml(full)}</span>`;
    }
    last = m.index + full.length;
  }
  if (last < line.length) {
    out += escapeHtml(line.slice(last));
  }
  return out;
}

const REQUEST_HEADER_LINE_RE = /^(\s*)(GET|HEAD|OPTIONS|POST|PUT|DELETE)(\s+)(\/\S*)(\s*)$/i;

function highlightDevToolDocument(text: string): string {
  const lines = text.split('\n');
  const htmlLines = lines.map((line) => {
    if (!line) return '';
    if (/^\s*(#|\/\/)/.test(line)) {
      return `<span class="italic text-muted-foreground/75">${escapeHtml(line)}</span>`;
    }
    const reqMatch = REQUEST_HEADER_LINE_RE.exec(line);
    if (reqMatch) {
      const [, lead, method, ws, rawPath, tail] = reqMatch;
      const qIdx = rawPath.indexOf('?');
      const pathPart = qIdx >= 0 ? rawPath.slice(0, qIdx) : rawPath;
      const queryPart = qIdx >= 0 ? rawPath.slice(qIdx) : '';
      return (
        escapeHtml(lead) +
        `<span class="${methodColorClass(method)}">${escapeHtml(method)}</span>` +
        escapeHtml(ws) +
        `<span class="font-medium text-teal-600 dark:text-teal-300">${escapeHtml(pathPart)}</span>` +
        (queryPart
          ? `<span class="text-cyan-600 dark:text-cyan-400">${escapeHtml(queryPart)}</span>`
          : '') +
        escapeHtml(tail)
      );
    }
    return highlightJsonBodyLine(line);
  });
  return htmlLines.join('\n') + (text.endsWith('\n') ? '\u200b' : '');
}

export function EsDevToolEditor({
  value,
  onChange,
  onCursorChange,
  blocks,
  activeBlock,
  onExecuteBlock,
  onFormatActiveBlock,
  disabled = false,
  className,
}: EsDevToolEditorProps) {
  const textareaRef = React.useRef<HTMLTextAreaElement | null>(null);
  const preRef = React.useRef<HTMLPreElement | null>(null);
  const gutterRef = React.useRef<HTMLDivElement | null>(null);

  const lines = React.useMemo(() => value.split('\n'), [value]);
  const highlightedHtml = React.useMemo(() => highlightDevToolDocument(value), [value]);

  const blockStartMap = React.useMemo(() => {
    const map = new Map<number, DevToolBlock>();
    for (const b of blocks) {
      map.set(b.startLine, b);
    }
    return map;
  }, [blocks]);

  const syncScroll = React.useCallback(() => {
    const ta = textareaRef.current;
    if (!ta) return;
    if (preRef.current) {
      preRef.current.scrollTop = ta.scrollTop;
      preRef.current.scrollLeft = ta.scrollLeft;
    }
    if (gutterRef.current) {
      gutterRef.current.scrollTop = ta.scrollTop;
    }
  }, []);

  React.useEffect(() => {
    syncScroll();
  }, [value, syncScroll]);

  function handleKeyDown(e: React.KeyboardEvent<HTMLTextAreaElement>) {
    const ta = e.currentTarget;

    if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
      e.preventDefault();
      if (activeBlock && !disabled) {
        onExecuteBlock(activeBlock);
      }
      return;
    }

    if ((e.ctrlKey || e.metaKey) && e.shiftKey && e.key.toLowerCase() === 'f') {
      e.preventDefault();
      onFormatActiveBlock();
      return;
    }

    if (e.key === 'Tab') {
      e.preventDefault();
      const start = ta.selectionStart ?? 0;
      const end = ta.selectionEnd ?? start;

      if (start === end && !e.shiftKey) {
        const next = `${value.slice(0, start)}  ${value.slice(end)}`;
        onChange(next);
        onCursorChange(start + 2);
        window.requestAnimationFrame(() => {
          ta.setSelectionRange(start + 2, start + 2);
          syncScroll();
        });
        return;
      }

      const lineStart = start === 0 ? 0 : value.lastIndexOf('\n', start - 1) + 1;
      const lineEndRaw = value.indexOf('\n', end);
      const lineEnd = lineEndRaw === -1 ? value.length : lineEndRaw;
      const selectedSlice = value.slice(lineStart, lineEnd);
      const selLines = selectedSlice.split('\n');

      let deltaFirst = 0;
      let deltaTotal = 0;
      const updatedLines = selLines.map((ln, idx) => {
        if (e.shiftKey) {
          const remove = ln.startsWith('  ') ? 2 : ln.startsWith(' ') ? 1 : 0;
          if (idx === 0) deltaFirst = -remove;
          deltaTotal -= remove;
          return ln.slice(remove);
        }
        if (idx === 0) deltaFirst = 2;
        deltaTotal += 2;
        return `  ${ln}`;
      });

      const next = `${value.slice(0, lineStart)}${updatedLines.join('\n')}${value.slice(lineEnd)}`;
      const nextStart = Math.max(lineStart, start + deltaFirst);
      const nextEnd = Math.max(nextStart, end + deltaTotal);
      onChange(next);
      onCursorChange(nextStart);
      window.requestAnimationFrame(() => {
        ta.setSelectionRange(nextStart, nextEnd);
        syncScroll();
      });
      return;
    }

    if (e.key === 'Enter' && !e.ctrlKey && !e.metaKey && !e.altKey) {
      const start = ta.selectionStart ?? 0;
      const end = ta.selectionEnd ?? start;
      const lineStart = start === 0 ? 0 : value.lastIndexOf('\n', start - 1) + 1;
      const beforeInLine = value.slice(lineStart, start);
      const leadingMatch = /^(\s*)/.exec(beforeInLine);
      const baseIndent = leadingMatch?.[1] ?? '';
      const trimmedBefore = beforeInLine.trimEnd();
      const extraIndent =
        trimmedBefore.endsWith('{') || trimmedBefore.endsWith('[') ? '  ' : '';
      const indent = `${baseIndent}${extraIndent}`;
      if (indent.length > 0) {
        e.preventDefault();
        const insertText = `\n${indent}`;
        const next = `${value.slice(0, start)}${insertText}${value.slice(end)}`;
        const nextPos = start + insertText.length;
        onChange(next);
        onCursorChange(nextPos);
        window.requestAnimationFrame(() => {
          ta.setSelectionRange(nextPos, nextPos);
          syncScroll();
        });
      }
    }
  }

  return (
    <div className={cn('relative flex min-h-0 flex-1 overflow-hidden bg-background', className)}>
      {/* Gutter: inline Play trigger + line numbers + active-block indicator */}
      <div
        ref={gutterRef}
        className="w-16 shrink-0 select-none overflow-hidden border-r border-border/70 bg-muted/25 py-3 pb-8 font-mono text-[11px] leading-5 text-muted-foreground/70"
      >
        {lines.map((_, idx) => {
          const block = blockStartMap.get(idx);
          const inActive =
            activeBlock !== null &&
            idx >= activeBlock.startLine &&
            idx <= activeBlock.endLine;
          return (
            <div
              key={idx}
              className={cn(
                'flex h-5 items-center justify-between border-l-2 pl-1.5 pr-2',
                inActive ? 'border-primary bg-primary/[0.08] text-foreground' : 'border-transparent',
              )}
            >
              {block ? (
                <button
                  type="button"
                  disabled={disabled}
                  onMouseDown={(ev) => ev.preventDefault()}
                  onClick={() => onExecuteBlock(block)}
                  aria-label={`执行 ${block.method} ${block.path}`}
                  title={`执行 ${block.method} ${block.path}`}
                  className={cn(
                    'inline-flex h-4 w-4 items-center justify-center rounded text-emerald-600 transition-colors hover:bg-emerald-500/20 dark:text-emerald-400',
                    disabled && 'cursor-not-allowed opacity-40',
                  )}
                >
                  <Play className="h-2.5 w-2.5 fill-current" />
                </button>
              ) : (
                <span aria-hidden="true" className="w-4" />
              )}
              <span aria-hidden="true">{idx + 1}</span>
            </div>
          );
        })}
      </div>

      {/* Synchronized Highlight Overlay + Transparent Textarea */}
      <div className="relative min-w-0 flex-1 overflow-hidden">
        <pre
          ref={preRef}
          aria-hidden="true"
          className="pointer-events-none absolute inset-0 m-0 overflow-hidden whitespace-pre pb-8 pl-3 pr-8 pt-3 font-mono text-xs leading-5 text-foreground"
          dangerouslySetInnerHTML={{ __html: highlightedHtml }}
        />
        <textarea
          ref={textareaRef}
          value={value}
          wrap="off"
          spellCheck={false}
          onScroll={syncScroll}
          onKeyDown={handleKeyDown}
          onChange={(e) => {
            onChange(e.target.value);
            onCursorChange(e.target.selectionStart ?? 0);
          }}
          onClick={(e) => onCursorChange(e.currentTarget.selectionStart ?? 0)}
          onKeyUp={(e) => onCursorChange(e.currentTarget.selectionStart ?? 0)}
          onSelect={(e) => onCursorChange(e.currentTarget.selectionStart ?? 0)}
          className="relative z-10 h-full w-full resize-none overflow-auto whitespace-pre bg-transparent p-3 font-mono text-xs leading-5 text-transparent caret-foreground outline-none selection:bg-primary/25"
        />
      </div>
    </div>
  );
}
