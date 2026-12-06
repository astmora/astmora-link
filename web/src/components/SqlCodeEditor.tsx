import * as React from 'react';

export interface SqlCompletionItem {
  label: string;
  detail: string;
  kind: 'table' | 'column' | 'keyword';
}

interface SqlCodeEditorProps {
  value: string;
  onChange: (value: string) => void;
  onExecute: (sqlToRun: string) => void;
  tables?: Array<{ name: string; columns?: string[] }>;
  placeholder?: string;
  className?: string;
}

const SQL_KEYWORDS = new Set([
  'SELECT',
  'FROM',
  'WHERE',
  'JOIN',
  'LEFT',
  'RIGHT',
  'INNER',
  'OUTER',
  'ON',
  'AS',
  'AND',
  'OR',
  'NOT',
  'IN',
  'IS',
  'NULL',
  'ORDER',
  'BY',
  'GROUP',
  'HAVING',
  'LIMIT',
  'OFFSET',
  'INSERT',
  'INTO',
  'VALUES',
  'UPDATE',
  'SET',
  'DELETE',
  'CREATE',
  'TABLE',
  'ALTER',
  'DROP',
  'INDEX',
  'SHOW',
  'DESCRIBE',
  'EXPLAIN',
  'DISTINCT',
  'COUNT',
  'SUM',
  'AVG',
  'MAX',
  'MIN',
  'ASC',
  'DESC',
  'LIKE',
  'BETWEEN',
  'CASE',
  'WHEN',
  'THEN',
  'ELSE',
  'END',
  'UNION',
  'ALL',
]);

function escapeHtml(raw: string): string {
  return raw.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
}

function highlightSqlToHtml(code: string): string {
  const tokenRe =
    /(--[^\n]*|\/\*[\s\S]*?\*\/|'(?:''|[^'])*'|"(?:""|[^"])*"|`[^`]*`|\b\d+(?:\.\d+)?\b|\b[A-Za-z_][A-Za-z0-9_]*\b)/g;
  let out = '';
  let lastIdx = 0;
  let match: RegExpExecArray | null;
  while ((match = tokenRe.exec(code)) !== null) {
    if (match.index > lastIdx) {
      out += escapeHtml(code.slice(lastIdx, match.index));
    }
    const tok = match[0];
    if (tok.startsWith('--') || tok.startsWith('/*')) {
      out += `<span class="text-slate-400/80 italic">${escapeHtml(tok)}</span>`;
    } else if (tok.startsWith("'") || tok.startsWith('"')) {
      out += `<span class="text-amber-500 dark:text-amber-300">${escapeHtml(tok)}</span>`;
    } else if (tok.startsWith('`')) {
      out += `<span class="text-cyan-600 dark:text-cyan-300">${escapeHtml(tok)}</span>`;
    } else if (/^\d/.test(tok)) {
      out += `<span class="text-violet-500 dark:text-violet-300">${escapeHtml(tok)}</span>`;
    } else if (SQL_KEYWORDS.has(tok.toUpperCase())) {
      out += `<span class="font-semibold text-sky-600 dark:text-sky-400">${escapeHtml(tok)}</span>`;
    } else {
      out += escapeHtml(tok);
    }
    lastIdx = match.index + tok.length;
  }
  if (lastIdx < code.length) {
    out += escapeHtml(code.slice(lastIdx));
  }
  return out.endsWith('\n') ? `${out} ` : out || ' ';
}

export function SqlCodeEditor({
  value,
  onChange,
  onExecute,
  tables = [],
  placeholder = '输入 SQL，支持 Ctrl+Enter 执行当前语句或选中片段…',
  className = '',
}: SqlCodeEditorProps) {
  const textareaRef = React.useRef<HTMLTextAreaElement | null>(null);
  const preRef = React.useRef<HTMLPreElement | null>(null);
  const gutterRef = React.useRef<HTMLDivElement | null>(null);

  const [acItems, setAcItems] = React.useState<SqlCompletionItem[]>([]);
  const [acIndex, setAcIndex] = React.useState(0);
  const [acOpen, setAcOpen] = React.useState(false);

  const lineCount = React.useMemo(() => Math.max(1, value.split('\n').length), [value]);
  const highlightedHtml = React.useMemo(() => highlightSqlToHtml(value), [value]);

  const allCandidates = React.useMemo<SqlCompletionItem[]>(() => {
    const items: SqlCompletionItem[] = [];
    const seenCols = new Set<string>();
    for (const tbl of tables) {
      items.push({ label: tbl.name, detail: 'Table', kind: 'table' });
      for (const col of tbl.columns ?? []) {
        if (!seenCols.has(col)) {
          seenCols.add(col);
          items.push({ label: col, detail: `${tbl.name}.${col}`, kind: 'column' });
        }
      }
    }
    for (const kw of SQL_KEYWORDS) {
      items.push({ label: kw, detail: 'SQL Keyword', kind: 'keyword' });
    }
    return items;
  }, [tables]);

  const syncScroll = () => {
    const ta = textareaRef.current;
    if (!ta) return;
    if (preRef.current) {
      preRef.current.scrollTop = ta.scrollTop;
      preRef.current.scrollLeft = ta.scrollLeft;
    }
    if (gutterRef.current) {
      gutterRef.current.scrollTop = ta.scrollTop;
    }
  };

  const computeAutocomplete = React.useCallback(
    (text: string, cursorPos: number, force = false) => {
      const before = text.slice(0, cursorPos);
      const wordMatch = before.match(/([A-Za-z_][A-Za-z0-9_]*)$/);
      const prefix = wordMatch?.[1] ?? '';
      if (!force && prefix.length < 2) {
        setAcOpen(false);
        return;
      }
      const lower = prefix.toLowerCase();
      const filtered = allCandidates
        .filter((item) =>
          !prefix ? item.kind !== 'keyword' : item.label.toLowerCase().startsWith(lower),
        )
        .slice(0, 12);
      if (filtered.length === 0) {
        setAcOpen(false);
        return;
      }
      setAcItems(filtered);
      setAcIndex(0);
      setAcOpen(true);
    },
    [allCandidates],
  );

  const acceptCompletion = (item: SqlCompletionItem) => {
    const ta = textareaRef.current;
    if (!ta) return;
    const pos = ta.selectionStart ?? value.length;
    const before = value.slice(0, pos);
    const after = value.slice(pos);
    const wordMatch = before.match(/([A-Za-z_][A-Za-z0-9_]*)$/);
    const start = wordMatch ? pos - wordMatch[1].length : pos;
    const nextVal = value.slice(0, start) + item.label + after;
    onChange(nextVal);
    setAcOpen(false);
    window.requestAnimationFrame(() => {
      const nextCursor = start + item.label.length;
      ta.focus();
      ta.setSelectionRange(nextCursor, nextCursor);
    });
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (acOpen && acItems.length > 0) {
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        setAcIndex((i) => (i + 1) % acItems.length);
        return;
      }
      if (e.key === 'ArrowUp') {
        e.preventDefault();
        setAcIndex((i) => (i - 1 + acItems.length) % acItems.length);
        return;
      }
      if (e.key === 'Enter' || e.key === 'Tab') {
        if (!e.ctrlKey && !e.metaKey) {
          e.preventDefault();
          acceptCompletion(acItems[acIndex]);
          return;
        }
      }
      if (e.key === 'Escape') {
        e.preventDefault();
        setAcOpen(false);
        return;
      }
    }

    if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
      e.preventDefault();
      setAcOpen(false);
      const ta = textareaRef.current;
      const selected =
        ta && ta.selectionStart !== ta.selectionEnd
          ? value.slice(ta.selectionStart, ta.selectionEnd).trim()
          : '';
      onExecute(selected || value);
      return;
    }

    if ((e.ctrlKey || e.metaKey) && e.code === 'Space') {
      e.preventDefault();
      computeAutocomplete(value, e.currentTarget.selectionStart ?? value.length, true);
      return;
    }

    if (e.key === 'Tab') {
      e.preventDefault();
      const ta = e.currentTarget;
      const start = ta.selectionStart ?? 0;
      const end = ta.selectionEnd ?? start;
      const next = `${value.slice(0, start)}  ${value.slice(end)}`;
      onChange(next);
      window.requestAnimationFrame(() => {
        ta.setSelectionRange(start + 2, start + 2);
      });
    }
  };

  return (
    <div
      className={`relative flex h-full w-full overflow-hidden bg-background font-mono text-xs ${className}`}
    >
      <div
        ref={gutterRef}
        aria-hidden="true"
        className="w-10 shrink-0 select-none overflow-hidden border-r border-border bg-muted/30 py-2.5 pr-2 text-right text-[11px] leading-5 text-muted-foreground/70"
      >
        {Array.from({ length: lineCount }, (_, idx) => (
          <div key={idx + 1}>{idx + 1}</div>
        ))}
      </div>

      <div className="relative flex-1 overflow-hidden">
        <pre
          ref={preRef}
          aria-hidden="true"
          className="pointer-events-none absolute inset-0 m-0 overflow-hidden whitespace-pre-wrap break-words px-3 py-2.5 font-mono text-xs leading-5 text-foreground"
          dangerouslySetInnerHTML={{ __html: highlightedHtml }}
        />
        <textarea
          ref={textareaRef}
          value={value}
          spellCheck={false}
          placeholder={placeholder}
          onScroll={syncScroll}
          onKeyDown={handleKeyDown}
          onBlur={() => {
            window.setTimeout(() => setAcOpen(false), 120);
          }}
          onChange={(e) => {
            const next = e.target.value;
            onChange(next);
            computeAutocomplete(next, e.target.selectionStart ?? next.length, false);
          }}
          className="relative z-10 h-full w-full resize-none bg-transparent px-3 py-2.5 font-mono text-xs leading-5 text-transparent caret-foreground outline-none placeholder:text-muted-foreground/60 selection:bg-primary/25"
        />

        {acOpen && acItems.length > 0 ? (
          <div className="absolute right-3 top-2 z-30 max-h-52 w-64 overflow-y-auto rounded-lg border border-border bg-popover p-1 shadow-xl">
            <div className="px-2 py-1 text-[10px] font-medium text-muted-foreground">
              智能补全 (↑↓ 选择 · Tab/Enter 填充)
            </div>
            {acItems.map((item, idx) => (
              <button
                key={`${item.kind}:${item.label}`}
                type="button"
                onMouseDown={(ev) => {
                  ev.preventDefault();
                  acceptCompletion(item);
                }}
                className={`flex w-full items-center justify-between gap-2 rounded px-2 py-1 text-left text-[11px] ${
                  idx === acIndex
                    ? 'bg-primary/15 text-foreground'
                    : 'text-muted-foreground hover:bg-muted/60'
                }`}
              >
                <span className="truncate font-mono font-medium text-foreground">{item.label}</span>
                <span className="shrink-0 text-[10px] opacity-75">{item.detail}</span>
              </button>
            ))}
          </div>
        ) : null}
      </div>
    </div>
  );
}
