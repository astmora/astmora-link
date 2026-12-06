import * as React from 'react';
import {
  Check,
  ChevronDown,
  ChevronRight,
  ChevronsDownUp,
  ChevronsUpDown,
  Code2,
  Copy,
  FolderTree,
  Search,
  X,
} from 'lucide-react';
import { cn } from '../../lib/utils';
import { Button } from '../ui/button';
import { Input } from '../ui/input';

interface EsJsonViewerProps {
  value: unknown;
  className?: string;
  contentClassName?: string;
  defaultMode?: 'tree' | 'code';
  onNotify?: (text: string, tone?: 'default' | 'error') => void;
}

const LARGE_PAYLOAD_THRESHOLD = 150_000;

function escapeHtml(raw: string): string {
  return raw.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
}

function escapeAndMark(raw: string, needleLower: string): string {
  if (!needleLower) return escapeHtml(raw);
  const lower = raw.toLowerCase();
  let out = '';
  let pos = 0;
  while (pos < raw.length) {
    const idx = lower.indexOf(needleLower, pos);
    if (idx === -1) {
      out += escapeHtml(raw.slice(pos));
      break;
    }
    if (idx > pos) {
      out += escapeHtml(raw.slice(pos, idx));
    }
    out += `<mark class="rounded-sm bg-amber-400/45 px-0.5 text-inherit">${escapeHtml(
      raw.slice(idx, idx + needleLower.length),
    )}</mark>`;
    pos = idx + needleLower.length;
  }
  return out;
}

function highlightJsonLine(line: string, needleLower: string): string {
  const tokenRe =
    /("(?:\\.|[^"\\])*")(\s*:)?|\b(true|false)\b|\bnull\b|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?/g;
  let out = '';
  let last = 0;
  let m: RegExpExecArray | null;
  while ((m = tokenRe.exec(line)) !== null) {
    if (m.index > last) {
      out += escapeAndMark(line.slice(last, m.index), needleLower);
    }
    const [full, strTok, colonPart, boolTok] = m;
    if (strTok !== undefined) {
      if (colonPart) {
        out += `<span class="text-sky-600 dark:text-sky-400">${escapeAndMark(
          strTok,
          needleLower,
        )}</span>${escapeAndMark(colonPart, needleLower)}`;
      } else {
        out += `<span class="text-emerald-600 dark:text-emerald-400">${escapeAndMark(
          strTok,
          needleLower,
        )}</span>`;
      }
    } else if (boolTok !== undefined) {
      out += `<span class="font-medium text-violet-600 dark:text-violet-400">${escapeAndMark(
        full,
        needleLower,
      )}</span>`;
    } else if (full === 'null') {
      out += `<span class="italic text-rose-500 dark:text-rose-400">${escapeAndMark(
        full,
        needleLower,
      )}</span>`;
    } else {
      out += `<span class="text-amber-600 dark:text-amber-400">${escapeAndMark(
        full,
        needleLower,
      )}</span>`;
    }
    last = m.index + full.length;
  }
  if (last < line.length) {
    out += escapeAndMark(line.slice(last), needleLower);
  }
  return out || ' ';
}

function MarkedText({ text, needle }: { text: string; needle: string }) {
  const q = needle.trim();
  if (!q) return <>{text}</>;
  const lower = text.toLowerCase();
  const qLower = q.toLowerCase();
  const parts: React.ReactNode[] = [];
  let pos = 0;
  let key = 0;
  while (pos < text.length) {
    const idx = lower.indexOf(qLower, pos);
    if (idx === -1) {
      parts.push(text.slice(pos));
      break;
    }
    if (idx > pos) parts.push(text.slice(pos, idx));
    parts.push(
      <mark key={key++} className="rounded-sm bg-amber-400/45 px-0.5 text-inherit">
        {text.slice(idx, idx + q.length)}
      </mark>,
    );
    pos = idx + q.length;
  }
  return <>{parts}</>;
}

function subtreeMatches(val: unknown, keyName: string | number | null, needleLower: string): boolean {
  if (!needleLower) return true;
  if (keyName !== null && String(keyName).toLowerCase().includes(needleLower)) {
    return true;
  }
  if (val === null || val === undefined) {
    return 'null'.includes(needleLower);
  }
  if (typeof val !== 'object') {
    return String(val).toLowerCase().includes(needleLower);
  }
  if (Array.isArray(val)) {
    return val.some((item, idx) => subtreeMatches(item, idx, needleLower));
  }
  return Object.entries(val as Record<string, unknown>).some(([k, v]) =>
    subtreeMatches(v, k, needleLower),
  );
}

interface TreeSignal {
  seq: number;
  mode: 'default' | 'expand' | 'collapse';
}

interface JsonTreeNodeProps {
  name: string | number | null;
  value: unknown;
  depth: number;
  isLast: boolean;
  needle: string;
  signal: TreeSignal;
  onCopyLeaf: (rawText: string) => void;
}

function JsonTreeNode({
  name,
  value,
  depth,
  isLast,
  needle,
  signal,
  onCopyLeaf,
}: JsonTreeNodeProps) {
  const isArray = Array.isArray(value);
  const isObject = value !== null && typeof value === 'object';
  const needleLower = needle.trim().toLowerCase();

  const [expanded, setExpanded] = React.useState<boolean>(() => depth < 2);

  React.useEffect(() => {
    if (signal.seq === 0) return;
    if (signal.mode === 'expand') setExpanded(true);
    else if (signal.mode === 'collapse') setExpanded(depth === 0);
    else setExpanded(depth < 2);
  }, [signal, depth]);

  React.useEffect(() => {
    if (!needleLower || !isObject) return;
    if (subtreeMatches(value, null, needleLower)) {
      setExpanded(true);
    }
  }, [needleLower, isObject, value]);

  const indentStyle = { paddingLeft: `${depth * 14}px` };

  const renderKeyPrefix = () => {
    if (name === null) return null;
    if (typeof name === 'number') {
      return <span className="mr-1 text-muted-foreground/75">{name}:</span>;
    }
    return (
      <>
        <span className="text-sky-600 dark:text-sky-400">
          "<MarkedText text={name} needle={needle} />"
        </span>
        <span className="mr-1.5 text-muted-foreground">:</span>
      </>
    );
  };

  if (!isObject) {
    let valEl: React.ReactNode;
    let copyVal: string;
    if (value === null || value === undefined) {
      copyVal = 'null';
      valEl = (
        <span className="italic text-rose-500 dark:text-rose-400">
          <MarkedText text="null" needle={needle} />
        </span>
      );
    } else if (typeof value === 'string') {
      copyVal = value;
      valEl = (
        <span className="break-all text-emerald-600 dark:text-emerald-400">
          "<MarkedText text={value} needle={needle} />"
        </span>
      );
    } else if (typeof value === 'boolean') {
      copyVal = String(value);
      valEl = (
        <span className="font-medium text-violet-600 dark:text-violet-400">
          <MarkedText text={copyVal} needle={needle} />
        </span>
      );
    } else {
      copyVal = String(value);
      valEl = (
        <span className="text-amber-600 dark:text-amber-400">
          <MarkedText text={copyVal} needle={needle} />
        </span>
      );
    }

    return (
      <div
        style={indentStyle}
        className="group flex items-start gap-1 rounded px-1 py-0.5 font-mono text-xs leading-5 hover:bg-muted/40"
      >
        <span className="inline-block w-3.5 shrink-0" />
        <div className="min-w-0 flex-1">
          {renderKeyPrefix()}
          {valEl}
          {!isLast && <span className="text-muted-foreground">,</span>}
        </div>
        <button
          type="button"
          onClick={() => onCopyLeaf(copyVal)}
          className="ml-1 shrink-0 rounded px-1 py-0.5 text-[10px] text-muted-foreground opacity-0 transition-opacity hover:bg-accent hover:text-foreground group-hover:opacity-100"
          title="复制值"
        >
          <Copy className="h-3 w-3" />
        </button>
      </div>
    );
  }

  const entries: [string | number, unknown][] = isArray
    ? (value as unknown[]).map((item, idx) => [idx, item])
    : Object.entries(value as Record<string, unknown>);
  const openBracket = isArray ? '[' : '{';
  const closeBracket = isArray ? ']' : '}';
  const countBadge = isArray ? `[${entries.length}]` : `{${entries.length} keys}`;

  if (entries.length === 0) {
    return (
      <div
        style={indentStyle}
        className="flex items-start gap-1 rounded px-1 py-0.5 font-mono text-xs leading-5 hover:bg-muted/40"
      >
        <span className="inline-block w-3.5 shrink-0" />
        <span>
          {renderKeyPrefix()}
          <span className="text-muted-foreground">
            {openBracket}
            {closeBracket}
          </span>
          {!isLast && <span className="text-muted-foreground">,</span>}
        </span>
      </div>
    );
  }

  return (
    <div className="font-mono text-xs leading-5">
      <div
        style={indentStyle}
        className="group flex items-center gap-1 rounded px-1 py-0.5 hover:bg-muted/40"
      >
        <button
          type="button"
          onClick={() => setExpanded((e) => !e)}
          className="inline-flex h-4 w-3.5 shrink-0 items-center justify-center rounded text-muted-foreground hover:text-foreground"
          aria-label={expanded ? '折叠' : '展开'}
        >
          {expanded ? <ChevronDown className="h-3 w-3" /> : <ChevronRight className="h-3 w-3" />}
        </button>
        <div
          className="flex min-w-0 flex-1 cursor-pointer items-center gap-1.5"
          onClick={() => setExpanded((e) => !e)}
        >
          <span>
            {renderKeyPrefix()}
            <span className="text-muted-foreground">{openBracket}</span>
          </span>
          {!expanded && (
            <>
              <span className="rounded bg-muted px-1.5 py-0 text-[10px] text-muted-foreground">
                {countBadge}
              </span>
              <span className="text-muted-foreground">
                {closeBracket}
                {!isLast ? ',' : ''}
              </span>
            </>
          )}
        </div>
        <button
          type="button"
          onClick={() => onCopyLeaf(JSON.stringify(value, null, 2))}
          className="ml-1 shrink-0 rounded px-1 py-0.5 text-[10px] text-muted-foreground opacity-0 transition-opacity hover:bg-accent hover:text-foreground group-hover:opacity-100"
          title="复制节点 JSON"
        >
          <Copy className="h-3 w-3" />
        </button>
      </div>
      {expanded && (
        <>
          {entries.map(([k, v], idx) => (
            <JsonTreeNode
              key={String(k)}
              name={k}
              value={v}
              depth={depth + 1}
              isLast={idx === entries.length - 1}
              needle={needle}
              signal={signal}
              onCopyLeaf={onCopyLeaf}
            />
          ))}
          <div style={indentStyle} className="px-1 py-0.5 text-muted-foreground">
            <span className="inline-block w-3.5 shrink-0" />
            {closeBracket}
            {!isLast ? ',' : ''}
          </div>
        </>
      )}
    </div>
  );
}

export function EsJsonViewer({
  value,
  className,
  contentClassName,
  defaultMode = 'tree',
  onNotify,
}: EsJsonViewerProps) {
  const formatted = React.useMemo(() => {
    if (typeof value === 'string') return value;
    if (value === undefined) return 'null';
    try {
      return JSON.stringify(value, null, 2);
    } catch {
      return String(value);
    }
  }, [value]);

  const isLarge = formatted.length > LARGE_PAYLOAD_THRESHOLD;
  const [mode, setMode] = React.useState<'tree' | 'code'>(() =>
    isLarge ? 'code' : defaultMode,
  );
  const [search, setSearch] = React.useState('');
  const [copied, setCopied] = React.useState(false);
  const [treeSignal, setTreeSignal] = React.useState<TreeSignal>({
    seq: 0,
    mode: 'default',
  });

  React.useEffect(() => {
    if (isLarge && mode === 'tree') {
      setMode('code');
    }
  }, [isLarge, mode]);

  const needleLower = search.trim().toLowerCase();
  const lines = React.useMemo(() => formatted.split('\n'), [formatted]);

  const highlightedLines = React.useMemo(() => {
    if (mode !== 'code') return [];
    if (isLarge) {
      return lines.map((line) => escapeAndMark(line, needleLower));
    }
    return lines.map((line) => highlightJsonLine(line, needleLower));
  }, [mode, isLarge, lines, needleLower]);

  function copyText(text: string, msg: string) {
    void navigator.clipboard.writeText(text);
    onNotify?.(msg);
  }

  function handleCopyAll() {
    copyText(formatted, 'JSON 已复制到剪贴板');
    setCopied(true);
    window.setTimeout(() => setCopied(false), 1400);
  }

  return (
    <div
      className={cn(
        'flex min-h-0 flex-col overflow-hidden rounded-lg border border-border/75 bg-card',
        className,
      )}
    >
      {/* Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border/60 bg-muted/30 px-2.5 py-1.5">
        <div className="flex items-center gap-1">
          <Button
            type="button"
            size="sm"
            variant={mode === 'tree' ? 'secondary' : 'ghost'}
            className="h-6 px-2 text-[11px]"
            onClick={() => setMode('tree')}
            title={isLarge ? '数据量较大，树视图可能较慢' : '树形折叠视图'}
          >
            <FolderTree className="h-3 w-3" />
            Tree
          </Button>
          <Button
            type="button"
            size="sm"
            variant={mode === 'code' ? 'secondary' : 'ghost'}
            className="h-6 px-2 text-[11px]"
            onClick={() => setMode('code')}
          >
            <Code2 className="h-3 w-3" />
            Code
          </Button>
          {mode === 'tree' && (
            <>
              <div className="mx-0.5 h-3.5 w-px bg-border/70" />
              <Button
                type="button"
                size="sm"
                variant="ghost"
                className="h-6 px-1.5 text-[11px]"
                onClick={() => setTreeSignal((s) => ({ seq: s.seq + 1, mode: 'expand' }))}
                title="全部展开"
              >
                <ChevronsUpDown className="h-3 w-3" />
                展开
              </Button>
              <Button
                type="button"
                size="sm"
                variant="ghost"
                className="h-6 px-1.5 text-[11px]"
                onClick={() => setTreeSignal((s) => ({ seq: s.seq + 1, mode: 'collapse' }))}
                title="全部折叠"
              >
                <ChevronsDownUp className="h-3 w-3" />
                折叠
              </Button>
            </>
          )}
          {isLarge && (
            <span className="ml-1 text-[10.5px] text-amber-600 dark:text-amber-400">
              大文档模式 ({Math.round(formatted.length / 1024)} KB)
            </span>
          )}
        </div>

        <div className="flex items-center gap-1.5">
          <div className="relative w-44">
            <Search className="pointer-events-none absolute left-2 top-1.5 h-3 w-3 text-muted-foreground" />
            <Input
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              placeholder="搜索 key / value…"
              className="h-6 pl-6 pr-6 font-mono text-[11px]"
            />
            {search && (
              <button
                type="button"
                onClick={() => setSearch('')}
                className="absolute right-1.5 top-1 text-muted-foreground hover:text-foreground"
                aria-label="清空搜索"
              >
                <X className="h-3 w-3" />
              </button>
            )}
          </div>
          <Button
            type="button"
            size="sm"
            variant="outline"
            className="h-6 px-2 text-[11px]"
            onClick={handleCopyAll}
          >
            {copied ? (
              <Check className="h-3 w-3 text-emerald-500" />
            ) : (
              <Copy className="h-3 w-3" />
            )}
            {copied ? '已复制' : '复制'}
          </Button>
        </div>
      </div>

      {/* Body */}
      <div className={cn('min-h-0 flex-1 overflow-auto p-2.5', contentClassName)}>
        {mode === 'tree' ? (
          <JsonTreeNode
            name={null}
            value={value === undefined ? null : value}
            depth={0}
            isLast
            needle={search}
            signal={treeSignal}
            onCopyLeaf={(txt) => copyText(txt, '已复制值')}
          />
        ) : (
          <div className="flex min-w-max font-mono text-xs leading-5">
            <div
              aria-hidden="true"
              className="select-none border-r border-border/50 pr-2.5 text-right text-[11px] text-muted-foreground/60"
            >
              {lines.map((_, idx) => (
                <div key={idx}>{idx + 1}</div>
              ))}
            </div>
            <pre className="m-0 pl-3 text-foreground">
              {highlightedLines.map((html, idx) => (
                <div
                  key={idx}
                  dangerouslySetInnerHTML={{ __html: html }}
                />
              ))}
            </pre>
          </div>
        )}
      </div>
    </div>
  );
}
