import * as React from 'react';
import { Search, Sparkles, X } from 'lucide-react';
import { cn } from '../lib/utils';
import { Button } from './ui/button';
import { Input } from './ui/input';

interface CodeFileEditorProps {
  filename: string;
  value: string;
  onChange: (next: string) => void;
  onSave?: () => void;
  hideFormatButton?: boolean;
  className?: string;
}

type LangKind = 'json' | 'yaml' | 'toml' | 'shell' | 'conf' | 'code' | 'plain';

function detectLang(filename: string): LangKind {
  const lower = filename.toLowerCase();
  const base = lower.split('/').pop() || lower;
  if (base.endsWith('.json') || base.endsWith('.jsonc')) return 'json';
  if (base.endsWith('.yml') || base.endsWith('.yaml')) return 'yaml';
  if (base.endsWith('.toml')) return 'toml';
  if (
    base.endsWith('.sh') ||
    base.endsWith('.bash') ||
    base.endsWith('.zsh') ||
    base === 'dockerfile' ||
    base.startsWith('dockerfile.') ||
    base === 'makefile'
  ) {
    return 'shell';
  }
  if (
    base.endsWith('.conf') ||
    base.endsWith('.cnf') ||
    base.endsWith('.ini') ||
    base.endsWith('.env') ||
    base.startsWith('.env.') ||
    base.endsWith('.service') ||
    base.endsWith('.timer') ||
    base.endsWith('.socket') ||
    base === 'nginx.conf' ||
    base === 'sshd_config' ||
    base === 'hosts'
  ) {
    return 'conf';
  }
  if (
    /\.(js|jsx|ts|tsx|py|rs|go|java|c|cpp|h|hpp|sql|css|html|xml|php|rb)$/.test(base)
  ) {
    return 'code';
  }
  return 'plain';
}

function escapeHtml(raw: string): string {
  return raw.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
}

const CODE_KEYWORDS = new Set([
  'if', 'then', 'else', 'elif', 'fi', 'for', 'in', 'do', 'done', 'while', 'case', 'esac',
  'function', 'return', 'export', 'local', 'true', 'false', 'null', 'nil', 'None', 'True', 'False',
  'const', 'let', 'var', 'fn', 'pub', 'struct', 'enum', 'impl', 'async', 'await', 'def', 'class',
  'import', 'from', 'as', 'try', 'except', 'catch', 'finally', 'server', 'location', 'upstream',
  'proxy_pass', 'listen', 'root', 'include', 'FROM', 'RUN', 'COPY', 'ADD', 'ENV', 'WORKDIR',
  'EXPOSE', 'CMD', 'ENTRYPOINT', 'SELECT', 'WHERE', 'INSERT', 'UPDATE', 'DELETE', 'CREATE',
]);

function highlightLine(line: string, lang: LangKind): string {
  if (!line) return '';
  if (lang === 'plain') return escapeHtml(line);

  // Full-line comments for conf / yaml / toml / shell
  if (
    (lang === 'conf' || lang === 'yaml' || lang === 'toml' || lang === 'shell') &&
    /^\s*[#;]/.test(line)
  ) {
    return `<span class="italic text-muted-foreground/75">${escapeHtml(line)}</span>`;
  }

  // INI / TOML / systemd section header [Unit]
  if ((lang === 'conf' || lang === 'toml') && /^\s*\[[^\]]+\]\s*$/.test(line)) {
    return `<span class="font-semibold text-fuchsia-600 dark:text-fuchsia-400">${escapeHtml(line)}</span>`;
  }

  // YAML / INI / ENV key: value or key=value highlight
  if (lang === 'yaml' || lang === 'toml' || lang === 'conf') {
    const kv = /^(\s*)([A-Za-z0-9_.-]+)(\s*[:=]\s*)(.*)$/.exec(line);
    if (kv) {
      const [, indent, key, sep, rest] = kv;
      return `${escapeHtml(indent)}<span class="text-sky-600 dark:text-sky-400">${escapeHtml(key)}</span><span class="text-muted-foreground">${escapeHtml(sep)}</span>${highlightTokens(rest, lang)}`;
    }
  }

  return highlightTokens(line, lang);
}

function highlightTokens(text: string, lang: LangKind): string {
  const tokenRe =
    /(#[^\n]*|\/\/[^\n]*|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|\$\{?[A-Za-z_][A-Za-z0-9_]*\}?|\b\d+(?:\.\d+)?\b|\b[A-Za-z_][A-Za-z0-9_-]*\b)/g;
  let out = '';
  let last = 0;
  let m: RegExpExecArray | null;
  while ((m = tokenRe.exec(text)) !== null) {
    if (m.index > last) out += escapeHtml(text.slice(last, m.index));
    const tok = m[0];
    if (
      (tok.startsWith('#') && lang !== 'json') ||
      (tok.startsWith('//') && (lang === 'code' || lang === 'json'))
    ) {
      out += `<span class="italic text-muted-foreground/75">${escapeHtml(tok)}</span>`;
    } else if (tok.startsWith('"') || tok.startsWith("'")) {
      // O(1) JSON property key detection (avoids O(N^2) text.slice on minified JSON)
      let isJsonKey = false;
      if (lang === 'json') {
        let j = m.index + tok.length;
        while (j < text.length && (text.charCodeAt(j) === 32 || text.charCodeAt(j) === 9 || text.charCodeAt(j) === 10 || text.charCodeAt(j) === 13)) {
          j++;
        }
        isJsonKey = j < text.length && text.charCodeAt(j) === 58; // ':'
      }
      if (isJsonKey) {
        out += `<span class="text-sky-600 dark:text-sky-400">${escapeHtml(tok)}</span>`;
      } else {
        out += `<span class="text-emerald-600 dark:text-emerald-400">${escapeHtml(tok)}</span>`;
      }
    } else if (tok.startsWith('$')) {
      out += `<span class="text-cyan-600 dark:text-cyan-300">${escapeHtml(tok)}</span>`;
    } else if (/^\d/.test(tok)) {
      out += `<span class="text-amber-600 dark:text-amber-400">${escapeHtml(tok)}</span>`;
    } else if (tok === 'null' || tok === 'nil' || tok === 'None') {
      out += `<span class="italic text-rose-500 dark:text-rose-400">${escapeHtml(tok)}</span>`;
    } else if (CODE_KEYWORDS.has(tok)) {
      out += `<span class="font-semibold text-violet-600 dark:text-violet-400">${escapeHtml(tok)}</span>`;
    } else {
      out += escapeHtml(tok);
    }
    last = m.index + tok.length;
  }
  if (last < text.length) out += escapeHtml(text.slice(last));
  return out;
}

export function CodeFileEditor({
  filename,
  value,
  onChange,
  onSave,
  hideFormatButton = false,
  className,
}: CodeFileEditorProps) {
  const lang = React.useMemo(() => detectLang(filename), [filename]);
  const textareaRef = React.useRef<HTMLTextAreaElement | null>(null);
  const preRef = React.useRef<HTMLPreElement | null>(null);
  const gutterRef = React.useRef<HTMLDivElement | null>(null);
  const [findOpen, setFindOpen] = React.useState(false);
  const [findQuery, setFindQuery] = React.useState('');
  const [findMatches, setFindMatches] = React.useState(0);

  const lines = React.useMemo(() => value.split('\n'), [value]);
  const highlightedHtml = React.useMemo(() => {
    // Keep syntax highlighting fast for large files (> 120KB falls back to plain)
    if (value.length > 120_000) {
      return escapeHtml(value) + (value.endsWith('\n') ? ' ' : '');
    }
    const html = lines.map((l) => highlightLine(l, lang)).join('\n');
    return value.endsWith('\n') ? `${html} ` : html || ' ';
  }, [lines, lang, value]);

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

  React.useEffect(() => {
    if (!findQuery.trim()) {
      setFindMatches(0);
      return;
    }
    const q = findQuery.toLowerCase();
    const low = value.toLowerCase();
    let count = 0;
    let pos = 0;
    while ((pos = low.indexOf(q, pos)) >= 0) {
      count += 1;
      pos += Math.max(1, q.length);
    }
    setFindMatches(count);
  }, [findQuery, value]);

  const jumpToNextMatch = () => {
    const ta = textareaRef.current;
    const q = findQuery.trim().toLowerCase();
    if (!ta || !q) return;
    const low = value.toLowerCase();
    const start = ta.selectionEnd ?? 0;
    let idx = low.indexOf(q, start);
    if (idx < 0) idx = low.indexOf(q, 0);
    if (idx >= 0) {
      ta.focus();
      ta.setSelectionRange(idx, idx + q.length);
      const lineIdx = value.slice(0, idx).split('\n').length - 1;
      ta.scrollTop = Math.max(0, lineIdx * 20 - 80);
      syncScroll();
    }
  };

  const handleFormatJson = () => {
    try {
      const parsed = JSON.parse(value);
      onChange(JSON.stringify(parsed, null, 2) + '\n');
    } catch {
      // ignore invalid JSON
    }
  };

  const handleKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {
      e.preventDefault();
      onSave?.();
      return;
    }
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'f') {
      e.preventDefault();
      setFindOpen(true);
      return;
    }
    if (e.key === 'Tab') {
      e.preventDefault();
      const ta = e.currentTarget;
      const start = ta.selectionStart;
      const end = ta.selectionEnd;
      const next = `${value.slice(0, start)}  ${value.slice(end)}`;
      onChange(next);
      window.requestAnimationFrame(() => {
        ta.selectionStart = ta.selectionEnd = start + 2;
      });
    }
  };

  return (
    <div className={cn('flex flex-col overflow-hidden rounded-md border border-border bg-card dark:bg-[#14171d]', className)}>
      {/* Mini editor toolbar */}
      <div className="flex items-center justify-between gap-2 border-b border-border/80 bg-muted/40 dark:bg-muted/20 px-2.5 py-1 text-[11px] text-muted-foreground">
        <div className="flex items-center gap-2">
          <span className="rounded border border-primary/20 bg-primary/10 px-1.5 py-0.5 font-mono text-[10px] font-medium uppercase text-primary">
            {lang}
          </span>
          <span>Tab=2空格 · Ctrl+S 保存 · Ctrl+F 查找</span>
        </div>
        <div className="flex items-center gap-1">
          {!hideFormatButton && lang === 'json' && (
            <Button
              type="button"
              size="sm"
              variant="ghost"
              className="h-6 px-2 text-[11px] text-muted-foreground hover:bg-accent hover:text-foreground"
              onClick={handleFormatJson}
            >
              <Sparkles className="h-3 w-3" />
              格式化 JSON
            </Button>
          )}
          <Button
            type="button"
            size="sm"
            variant="ghost"
            className="h-6 px-2 text-[11px] text-muted-foreground hover:bg-accent hover:text-foreground"
            onClick={() => setFindOpen((v) => !v)}
          >
            <Search className="h-3 w-3" />
            查找
          </Button>
        </div>
      </div>

      {findOpen && (
        <div className="flex items-center gap-1.5 border-b border-border/80 bg-muted/30 px-2.5 py-1 text-xs">
          <Search className="h-3.5 w-3.5 text-muted-foreground" />
          <Input
            autoFocus
            value={findQuery}
            onChange={(e) => setFindQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') {
                e.preventDefault();
                jumpToNextMatch();
              } else if (e.key === 'Escape') {
                setFindOpen(false);
              }
            }}
            placeholder="查找文本（Enter 跳至下一处）…"
            className="h-6 flex-1 bg-background font-mono text-xs text-foreground"
          />
          <span className="font-mono text-[10.5px] text-muted-foreground">{findMatches} 处匹配</span>
          <Button
            type="button"
            size="sm"
            variant="ghost"
            className="h-6 px-2 text-[11px] text-foreground hover:bg-accent"
            onClick={jumpToNextMatch}
          >
            下一个
          </Button>
          <button
            type="button"
            onClick={() => setFindOpen(false)}
            className="rounded p-0.5 text-muted-foreground hover:bg-accent hover:text-foreground"
          >
            <X className="h-3.5 w-3.5" />
          </button>
        </div>
      )}

      {/* Line-numbered syntax highlighted editor body */}
      <div className="relative flex min-h-0 flex-1 overflow-hidden font-mono text-xs leading-5">
        <div
          ref={gutterRef}
          aria-hidden="true"
          className="w-11 shrink-0 select-none overflow-hidden border-r border-border/70 bg-muted/30 dark:bg-black/20 pb-8 pr-2 pt-2.5 text-right text-[11px] text-muted-foreground/70"
        >
          {lines.map((_, i) => (
            <div key={i} className="leading-5">
              {i + 1}
            </div>
          ))}
        </div>

        <div className="relative min-w-0 flex-1 overflow-hidden">
          <pre
            ref={preRef}
            aria-hidden="true"
            className="pointer-events-none absolute inset-0 m-0 overflow-hidden whitespace-pre p-2.5 pb-8 font-mono text-xs leading-5 text-foreground"
            dangerouslySetInnerHTML={{ __html: highlightedHtml }}
          />
          <textarea
            ref={textareaRef}
            value={value}
            onChange={(e) => onChange(e.target.value)}
            onScroll={syncScroll}
            onKeyDown={handleKeyDown}
            spellCheck={false}
            wrap="off"
            className="relative z-10 h-full w-full resize-none overflow-auto whitespace-pre bg-transparent p-2.5 pb-8 font-mono text-xs leading-5 text-transparent caret-foreground outline-none selection:bg-primary/25"
          />
        </div>
      </div>
    </div>
  );
}
