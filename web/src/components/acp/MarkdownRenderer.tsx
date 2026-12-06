import { Fragment, useMemo, type ReactNode } from 'react';
import { Check, Copy } from 'lucide-react';
import { cn } from '../../lib/utils';

type Alignment = 'left' | 'center' | 'right';

type MdBlock =
  | { kind: 'code'; lang: string; content: string }
  | { kind: 'table'; headers: string[]; alignments: Alignment[]; rows: string[][] }
  | { kind: 'heading'; level: number; text: string }
  | { kind: 'hr' }
  | { kind: 'blockquote'; lines: string[] }
  | { kind: 'ul'; items: { text: string; indent: number }[] }
  | { kind: 'ol'; items: { num: string; text: string; indent: number }[] }
  | { kind: 'paragraph'; lines: string[] };

function isTableSeparatorLine(line: string): boolean {
  const trimmed = line.trim();
  if (!trimmed.includes('|') || !trimmed.includes('-')) return false;
  const cells = splitTableRow(trimmed);
  if (cells.length === 0) return false;
  return cells.every((c) => /^:?-{1,}:?$/.test(c.trim()));
}

function splitTableRow(line: string): string[] {
  let trimmed = line.trim();
  if (trimmed.startsWith('|')) trimmed = trimmed.slice(1);
  if (trimmed.endsWith('|')) trimmed = trimmed.slice(0, -1);
  // Split on unescaped pipes
  const cells: string[] = [];
  let current = '';
  for (let i = 0; i < trimmed.length; i++) {
    if (trimmed[i] === '\\' && trimmed[i + 1] === '|') {
      current += '|';
      i += 1;
    } else if (trimmed[i] === '|') {
      cells.push(current.trim());
      current = '';
    } else {
      current += trimmed[i];
    }
  }
  cells.push(current.trim());
  return cells;
}

function parseAlignments(sepLine: string): Alignment[] {
  return splitTableRow(sepLine).map((cell) => {
    const t = cell.trim();
    const left = t.startsWith(':');
    const right = t.endsWith(':');
    if (left && right) return 'center';
    if (right) return 'right';
    return 'left';
  });
}

function parseMarkdownBlocks(text: string): MdBlock[] {
  const normalized = text.replace(/\r\n/g, '\n');
  const lines = normalized.split('\n');
  const blocks: MdBlock[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];
    const trimmed = line.trim();

    if (!trimmed) {
      i += 1;
      continue;
    }

    // Fenced code block (``` or ~~~)
    const fenceMatch = trimmed.match(/^(`{3,}|~{3,})([a-zA-Z0-9_+-]*)/);
    if (fenceMatch) {
      const fence = fenceMatch[1];
      const lang = fenceMatch[2] || '';
      const codeLines: string[] = [];
      i += 1;
      while (i < lines.length) {
        if (lines[i].trim().startsWith(fence)) {
          i += 1;
          break;
        }
        codeLines.push(lines[i]);
        i += 1;
      }
      blocks.push({ kind: 'code', lang, content: codeLines.join('\n') });
      continue;
    }

    // Horizontal rule
    if (/^(-{3,}|\*{3,}|_{3,})$/.test(trimmed)) {
      blocks.push({ kind: 'hr' });
      i += 1;
      continue;
    }

    // Heading
    const headingMatch = trimmed.match(/^(#{1,4})\s+(.*)$/);
    if (headingMatch) {
      blocks.push({
        kind: 'heading',
        level: headingMatch[1].length,
        text: headingMatch[2].trim(),
      });
      i += 1;
      continue;
    }

    // GFM Table: header row + separator row
    if (
      trimmed.includes('|') &&
      i + 1 < lines.length &&
      isTableSeparatorLine(lines[i + 1])
    ) {
      const headers = splitTableRow(line);
      const alignments = parseAlignments(lines[i + 1]);
      const rows: string[][] = [];
      i += 2;
      while (i < lines.length) {
        const rowTrimmed = lines[i].trim();
        if (!rowTrimmed || !rowTrimmed.includes('|')) break;
        if (/^(-{3,}|\*{3,}|`{3,})/.test(rowTrimmed)) break;
        rows.push(splitTableRow(lines[i]));
        i += 1;
      }
      blocks.push({ kind: 'table', headers, alignments, rows });
      continue;
    }

    // Blockquote
    if (trimmed.startsWith('>')) {
      const quoteLines: string[] = [];
      while (i < lines.length && lines[i].trim().startsWith('>')) {
        quoteLines.push(lines[i].trim().replace(/^>\s?/, ''));
        i += 1;
      }
      blocks.push({ kind: 'blockquote', lines: quoteLines });
      continue;
    }

    // Unordered list
    const ulFirst = line.match(/^(\s*)[-*•]\s+(.*)$/);
    if (ulFirst) {
      const items: { text: string; indent: number }[] = [];
      while (i < lines.length) {
        const m = lines[i].match(/^(\s*)[-*•]\s+(.*)$/);
        if (!m) break;
        items.push({ indent: Math.min(3, Math.floor(m[1].length / 2)), text: m[2] });
        i += 1;
      }
      blocks.push({ kind: 'ul', items });
      continue;
    }

    // Ordered list
    const olFirst = line.match(/^(\s*)(\d+)[.)]\s+(.*)$/);
    if (olFirst) {
      const items: { num: string; text: string; indent: number }[] = [];
      while (i < lines.length) {
        const m = lines[i].match(/^(\s*)(\d+)[.)]\s+(.*)$/);
        if (!m) break;
        items.push({
          indent: Math.min(3, Math.floor(m[1].length / 2)),
          num: m[2],
          text: m[3],
        });
        i += 1;
      }
      blocks.push({ kind: 'ol', items });
      continue;
    }

    // Regular paragraph (stop before next structural block)
    const paraLines: string[] = [];
    while (i < lines.length) {
      const cur = lines[i];
      const curTrim = cur.trim();
      if (!curTrim) break;
      if (
        /^(`{3,}|~{3,})/.test(curTrim) ||
        /^(#{1,4})\s+/.test(curTrim) ||
        /^(-{3,}|\*{3,}|_{3,})$/.test(curTrim) ||
        curTrim.startsWith('>') ||
        /^(\s*)[-*•]\s+/.test(cur) ||
        /^(\s*)\d+[.)]\s+/.test(cur) ||
        (curTrim.includes('|') && i + 1 < lines.length && isTableSeparatorLine(lines[i + 1]))
      ) {
        break;
      }
      paraLines.push(cur);
      i += 1;
    }
    if (paraLines.length > 0) {
      blocks.push({ kind: 'paragraph', lines: paraLines });
    } else {
      // Defensive fallback so loop always advances
      blocks.push({ kind: 'paragraph', lines: [line] });
      i += 1;
    }
  }

  return blocks;
}

function renderInlineMarkdown(text: string, keyPrefix: string): ReactNode[] {
  const pattern =
    /(`[^`]+`|\*\*[^*]+\*\*|~~[^~]+~~|\*[^*\s][^*]*\*|\[[^\]]+\]\((https?:\/\/[^\s)]+)\))/g;
  const nodes: ReactNode[] = [];
  let lastIndex = 0;
  let match: RegExpExecArray | null;
  let idx = 0;

  while ((match = pattern.exec(text)) !== null) {
    if (match.index > lastIndex) {
      nodes.push(
        <Fragment key={`${keyPrefix}-t-${idx++}`}>
          {text.slice(lastIndex, match.index)}
        </Fragment>,
      );
    }
    const tok = match[0];
    if (tok.startsWith('`') && tok.endsWith('`')) {
      nodes.push(
        <code
          key={`${keyPrefix}-c-${idx++}`}
          className="rounded border border-border/60 bg-muted/80 px-1.5 py-[1px] font-mono text-[11.5px] text-foreground"
        >
          {tok.slice(1, -1)}
        </code>,
      );
    } else if (tok.startsWith('**') && tok.endsWith('**')) {
      nodes.push(
        <strong key={`${keyPrefix}-b-${idx++}`} className="font-semibold text-foreground">
          {renderInlineMarkdown(tok.slice(2, -2), `${keyPrefix}-bi-${idx}`)}
        </strong>,
      );
    } else if (tok.startsWith('~~') && tok.endsWith('~~')) {
      nodes.push(
        <del key={`${keyPrefix}-d-${idx++}`} className="text-muted-foreground line-through">
          {tok.slice(2, -2)}
        </del>,
      );
    } else if (tok.startsWith('*') && tok.endsWith('*')) {
      nodes.push(
        <em key={`${keyPrefix}-e-${idx++}`} className="italic text-foreground/95">
          {tok.slice(1, -1)}
        </em>,
      );
    } else if (tok.startsWith('[')) {
      const linkMatch = tok.match(/^\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)$/);
      if (linkMatch) {
        nodes.push(
          <a
            key={`${keyPrefix}-a-${idx++}`}
            href={linkMatch[2]}
            target="_blank"
            rel="noreferrer"
            className="text-primary underline decoration-primary/40 underline-offset-2 hover:decoration-primary"
          >
            {linkMatch[1]}
          </a>,
        );
      } else {
        nodes.push(<Fragment key={`${keyPrefix}-r-${idx++}`}>{tok}</Fragment>);
      }
    }
    lastIndex = match.index + tok.length;
  }

  if (lastIndex < text.length) {
    nodes.push(
      <Fragment key={`${keyPrefix}-tail-${idx}`}>{text.slice(lastIndex)}</Fragment>,
    );
  }
  return nodes;
}

export function MarkdownRenderer({
  text,
  copiedKey,
  onCopyCode,
}: {
  text: string;
  copiedKey: string | null;
  onCopyCode: (key: string, code: string) => void;
}) {
  const blocks = useMemo(() => parseMarkdownBlocks(text), [text]);

  return (
    <div className="space-y-2.5 text-[13px] leading-[1.68] text-foreground/95">
      {blocks.map((block, bi) => {
        switch (block.kind) {
          case 'code': {
            const codeKey = `code-${bi}-${block.content.length}`;
            const lineCount = block.content ? block.content.split('\n').length : 0;
            return (
              <div
                key={codeKey}
                className="overflow-hidden rounded-lg border border-border/80 bg-muted/30 dark:bg-[#14171d] text-foreground shadow-sm"
              >
                <div className="flex items-center justify-between border-b border-border/70 bg-muted/50 dark:bg-muted/25 px-3 py-1.5 text-[11px] text-muted-foreground">
                  <div className="flex items-center gap-2">
                    <span className="font-mono font-medium text-foreground/85">
                      {block.lang || 'text'}
                    </span>
                    {lineCount > 1 && (
                      <span className="font-mono text-[10px] text-muted-foreground/80">{lineCount} 行</span>
                    )}
                  </div>
                  <button
                    type="button"
                    onClick={() => onCopyCode(codeKey, block.content)}
                    className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[10.5px] transition-colors hover:bg-accent hover:text-foreground"
                  >
                    {copiedKey === codeKey ? (
                      <>
                        <Check className="h-3 w-3 text-emerald-600 dark:text-emerald-400" />
                        <span className="text-emerald-600 dark:text-emerald-400">已复制</span>
                      </>
                    ) : (
                      <>
                        <Copy className="h-3 w-3" />
                        <span>复制</span>
                      </>
                    )}
                  </button>
                </div>
                <pre className="overflow-x-auto p-3 font-mono text-[12px] leading-[1.55] text-foreground">
                  <code>{block.content}</code>
                </pre>
              </div>
            );
          }

          case 'table': {
            const colCount = Math.max(
              block.headers.length,
              ...block.rows.map((r) => r.length),
            );
            return (
              <div
                key={`tbl-${bi}`}
                className="overflow-x-auto rounded-lg border border-border/80 bg-background/55"
              >
                <table className="w-full border-collapse text-left text-[12px]">
                  <thead>
                    <tr className="border-b border-border/80 bg-muted/55">
                      {Array.from({ length: colCount }).map((_, ci) => {
                        const align = block.alignments[ci] || 'left';
                        return (
                          <th
                            key={`th-${bi}-${ci}`}
                            className={cn(
                              'whitespace-nowrap px-3 py-2 text-[11.5px] font-semibold text-foreground',
                              align === 'right' && 'text-right',
                              align === 'center' && 'text-center',
                            )}
                          >
                            {renderInlineMarkdown(block.headers[ci] || '', `th-${bi}-${ci}`)}
                          </th>
                        );
                      })}
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-border/55">
                    {block.rows.map((row, ri) => (
                      <tr
                        key={`tr-${bi}-${ri}`}
                        className="transition-colors hover:bg-accent/30"
                      >
                        {Array.from({ length: colCount }).map((_, ci) => {
                          const align = block.alignments[ci] || 'left';
                          const cell = row[ci] || '';
                          const looksNumeric = /^[\d.,%+\-\s/]+[KMGTPiBms%]*$/i.test(cell.trim());
                          return (
                            <td
                              key={`td-${bi}-${ri}-${ci}`}
                              className={cn(
                                'px-3 py-1.5 align-top text-foreground/90',
                                looksNumeric && 'font-mono text-[11.5px] tabular-nums',
                                align === 'right' && 'text-right',
                                align === 'center' && 'text-center',
                              )}
                            >
                              {renderInlineMarkdown(cell, `td-${bi}-${ri}-${ci}`)}
                            </td>
                          );
                        })}
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            );
          }

          case 'heading': {
            const cls =
              block.level === 1
                ? 'pt-2 text-[15px] font-semibold tracking-tight text-foreground'
                : block.level === 2
                  ? 'pt-1.5 text-[14px] font-semibold tracking-tight text-foreground'
                  : 'pt-1 text-[13px] font-semibold text-foreground';
            return (
              <div key={`h-${bi}`} className={cls}>
                {renderInlineMarkdown(block.text, `h-${bi}`)}
              </div>
            );
          }

          case 'hr':
            return <hr key={`hr-${bi}`} className="my-2 border-border/70" />;

          case 'blockquote':
            return (
              <blockquote
                key={`bq-${bi}`}
                className="space-y-1 rounded-r-md border-l-2 border-primary/50 bg-muted/35 px-3 py-1.5 text-[12.5px] text-muted-foreground"
              >
                {block.lines.map((l, li) => (
                  <p key={`bql-${bi}-${li}`} className="break-words">
                    {renderInlineMarkdown(l, `bql-${bi}-${li}`)}
                  </p>
                ))}
              </blockquote>
            );

          case 'ul':
            return (
              <ul key={`ul-${bi}`} className="space-y-1">
                {block.items.map((item, li) => (
                  <li
                    key={`uli-${bi}-${li}`}
                    style={{ paddingLeft: `${item.indent * 14 + 4}px` }}
                    className="flex items-start gap-2"
                  >
                    <span className="mt-[8px] h-1.5 w-1.5 shrink-0 rounded-full bg-primary/65" />
                    <span className="min-w-0 flex-1 break-words">
                      {renderInlineMarkdown(item.text, `uli-${bi}-${li}`)}
                    </span>
                  </li>
                ))}
              </ul>
            );

          case 'ol':
            return (
              <ol key={`ol-${bi}`} className="space-y-1">
                {block.items.map((item, li) => (
                  <li
                    key={`oli-${bi}-${li}`}
                    style={{ paddingLeft: `${item.indent * 14 + 2}px` }}
                    className="flex items-start gap-2"
                  >
                    <span className="mt-[1px] shrink-0 font-mono text-[11.5px] font-medium text-muted-foreground">
                      {item.num}.
                    </span>
                    <span className="min-w-0 flex-1 break-words">
                      {renderInlineMarkdown(item.text, `oli-${bi}-${li}`)}
                    </span>
                  </li>
                ))}
              </ol>
            );

          case 'paragraph':
            return (
              <p key={`p-${bi}`} className="break-words whitespace-pre-wrap">
                {block.lines.map((l, li) => (
                  <Fragment key={`pl-${bi}-${li}`}>
                    {li > 0 && <br />}
                    {renderInlineMarkdown(l, `pl-${bi}-${li}`)}
                  </Fragment>
                ))}
              </p>
            );
        }
      })}
    </div>
  );
}
