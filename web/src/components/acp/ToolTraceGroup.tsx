import { useMemo, useState } from 'react';
import {
  Brain,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Copy,
  FileCode2,
  FolderSearch,
  Globe,
  Loader2,
  Terminal,
  Wrench,
  XCircle,
} from 'lucide-react';
import { cn } from '../../lib/utils';
import type { ChatToolCall } from './types';

function extractToolPreview(tool: ChatToolCall): string {
  const detail = (tool.detail || '').trim();
  if (detail && detail.toLowerCase() !== tool.name.toLowerCase()) {
    return detail.replace(/\s+/g, ' ').slice(0, 140);
  }
  const args = tool.arguments;
  if (typeof args === 'string' && args.trim()) {
    return args.trim().replace(/\s+/g, ' ').slice(0, 140);
  }
  if (args && typeof args === 'object' && !Array.isArray(args)) {
    const obj = args as Record<string, unknown>;
    const priorityKeys = [
      'command',
      'cmd',
      'description',
      'file_path',
      'path',
      'pattern',
      'query',
      'url',
      'target',
      'action',
      'script',
      'prompt',
    ];
    for (const k of priorityKeys) {
      const val = obj[k];
      if (typeof val === 'string' && val.trim()) {
        return val.trim().replace(/\s+/g, ' ').slice(0, 140);
      }
    }
    // Fallback: pick first concise string field
    for (const val of Object.values(obj)) {
      if (typeof val === 'string' && val.trim()) {
        return val.trim().replace(/\s+/g, ' ').slice(0, 120);
      }
    }
  }
  return '';
}

function toolKindIcon(name: string) {
  const lower = name.toLowerCase();
  if (lower.includes('bash') || lower.includes('shell') || lower.includes('exec') || lower.includes('terminal')) {
    return Terminal;
  }
  if (lower.includes('read') || lower.includes('edit') || lower.includes('write') || lower.includes('file')) {
    return FileCode2;
  }
  if (lower.includes('grep') || lower.includes('glob') || lower.includes('find') || lower.includes('search')) {
    return FolderSearch;
  }
  if (lower.includes('web') || lower.includes('http') || lower.includes('fetch')) {
    return Globe;
  }
  return Wrench;
}

function ToolRow({ tool }: { tool: ChatToolCall }) {
  const [open, setOpen] = useState(false);
  const [copied, setCopied] = useState(false);
  const running = tool.status === 'running';
  const failed = tool.status === 'failed';
  const preview = useMemo(() => extractToolPreview(tool), [tool]);
  const Icon = toolKindIcon(tool.name);

  const argsText = useMemo(() => {
    if (
      !tool.arguments ||
      (typeof tool.arguments === 'object' && Object.keys(tool.arguments as object).length === 0)
    ) {
      return '';
    }
    try {
      return typeof tool.arguments === 'string'
        ? tool.arguments
        : JSON.stringify(tool.arguments, null, 2);
    } catch {
      return String(tool.arguments);
    }
  }, [tool.arguments]);

  const hasDetails = Boolean(argsText || tool.output);

  return (
    <div className="border-t border-border/50 first:border-t-0">
      <button
        type="button"
        onClick={() => hasDetails && setOpen((v) => !v)}
        className={cn(
          'flex w-full items-center gap-2 px-3 py-1.5 text-left text-[11.5px] transition-colors',
          hasDetails ? 'cursor-pointer hover:bg-accent/40' : 'cursor-default',
        )}
      >
        {running ? (
          <Loader2 className="h-3 w-3 shrink-0 animate-spin text-primary" />
        ) : failed ? (
          <XCircle className="h-3 w-3 shrink-0 text-destructive" />
        ) : (
          <CheckCircle2 className="h-3 w-3 shrink-0 text-emerald-500" />
        )}
        <Icon className="h-3 w-3 shrink-0 text-muted-foreground/85" />
        <span className="shrink-0 font-mono text-[11px] font-medium text-foreground">
          {tool.name}
        </span>
        {preview ? (
          <span
            className="min-w-0 flex-1 truncate font-mono text-[11px] text-muted-foreground"
            title={preview}
          >
            {preview}
          </span>
        ) : (
          <span className="min-w-0 flex-1 text-[10.5px] text-muted-foreground/60">
            {running ? '执行中…' : failed ? '执行失败' : '已完成'}
          </span>
        )}
        {hasDetails && (
          <span className="ml-auto shrink-0 text-muted-foreground/70">
            {open ? <ChevronDown className="h-3 w-3" /> : <ChevronRight className="h-3 w-3" />}
          </span>
        )}
      </button>

      {open && hasDetails && (
        <div className="space-y-2 border-t border-border/45 bg-background/75 px-3 py-2 font-mono text-[11px]">
          {argsText && (
            <div>
              <div className="mb-1 flex items-center justify-between font-sans text-[10px] font-medium text-muted-foreground">
                <span>输入参数</span>
                <button
                  type="button"
                  onClick={() => {
                    void navigator.clipboard.writeText(argsText);
                    setCopied(true);
                    window.setTimeout(() => setCopied(false), 1200);
                  }}
                  className="inline-flex items-center gap-1 rounded px-1 py-0.5 hover:bg-accent hover:text-foreground"
                >
                  {copied ? (
                    <Check className="h-2.5 w-2.5 text-emerald-500" />
                  ) : (
                    <Copy className="h-2.5 w-2.5" />
                  )}
                  <span>{copied ? '已复制' : '复制'}</span>
                </button>
              </div>
              <pre className="max-h-40 overflow-auto rounded-md border border-border/50 bg-muted/50 p-2 text-[11px] leading-snug whitespace-pre-wrap break-all text-foreground/90">
                {argsText}
              </pre>
            </div>
          )}
          {tool.output && (
            <div>
              <div className="mb-1 font-sans text-[10px] font-medium text-muted-foreground">
                执行输出
              </div>
              <pre className="max-h-56 overflow-auto rounded-md border border-border/50 bg-muted/50 p-2 text-[11px] leading-snug whitespace-pre-wrap break-all text-foreground/90">
                {tool.output}
              </pre>
            </div>
          )}
        </div>
      )}
    </div>
  );
}

export function ToolTraceGroup({
  tools,
  streaming,
  hasAnswer,
}: {
  tools: ChatToolCall[];
  streaming?: boolean;
  hasAnswer: boolean;
}) {
  const [manualOpen, setManualOpen] = useState<boolean | null>(null);

  const runningTool = tools.find((t) => t.status === 'running');
  const failedCount = tools.filter((t) => t.status === 'failed').length;
  const completedCount = tools.filter((t) => t.status === 'completed').length;

  // Compact summary like `Bash ×3` or `Read · Edit · Bash`
  const summaryTags = useMemo(() => {
    const counts = new Map<string, number>();
    for (const t of tools) {
      counts.set(t.name, (counts.get(t.name) || 0) + 1);
    }
    return Array.from(counts.entries()).map(([name, cnt]) =>
      cnt > 1 ? `${name} ×${cnt}` : name,
    );
  }, [tools]);

  const runningPreview = runningTool ? extractToolPreview(runningTool) : '';
  // Auto-open while tools are actively running or before answer arrives; auto-collapse cleanly once answer renders.
  const isOpen = manualOpen ?? (Boolean(runningTool) || (Boolean(streaming) && !hasAnswer));

  return (
    <div className="overflow-hidden rounded-lg border border-border/75 bg-sidebar/55">
      <button
        type="button"
        onClick={() => setManualOpen(!isOpen)}
        className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-[11.5px] transition-colors hover:bg-accent/40"
      >
        {runningTool ? (
          <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin text-primary" />
        ) : failedCount > 0 ? (
          <XCircle className="h-3.5 w-3.5 shrink-0 text-destructive" />
        ) : (
          <CheckCircle2 className="h-3.5 w-3.5 shrink-0 text-emerald-500" />
        )}

        <span className="shrink-0 font-medium text-foreground/90">
          {runningTool
            ? `正在调用 ${runningTool.name}`
            : failedCount > 0
              ? `执行 ${tools.length} 个步骤（${failedCount} 项异常）`
              : `已执行 ${completedCount || tools.length} 个工具步骤`}
        </span>

        {runningTool && runningPreview ? (
          <span className="min-w-0 flex-1 truncate font-mono text-[11px] text-muted-foreground">
            {runningPreview}
          </span>
        ) : (
          <div className="flex min-w-0 flex-1 items-center gap-1 overflow-hidden">
            {summaryTags.slice(0, 4).map((tag) => (
              <span
                key={tag}
                className="shrink-0 rounded bg-background/80 px-1.5 py-0 font-mono text-[10px] text-muted-foreground ring-1 ring-inset ring-border/60"
              >
                {tag}
              </span>
            ))}
          </div>
        )}

        <span className="ml-auto shrink-0 text-muted-foreground">
          {isOpen ? <ChevronDown className="h-3.5 w-3.5" /> : <ChevronRight className="h-3.5 w-3.5" />}
        </span>
      </button>

      {isOpen && (
        <div className="border-t border-border/60 bg-background/35">
          {tools.map((tool) => (
            <ToolRow key={tool.call_id} tool={tool} />
          ))}
        </div>
      )}
    </div>
  );
}

export function ThinkingBlock({
  thinking,
  streaming,
  hasAnswer,
}: {
  thinking: string;
  streaming?: boolean;
  hasAnswer: boolean;
}) {
  const [manualOpen, setManualOpen] = useState<boolean | null>(null);
  const isOpen = manualOpen ?? Boolean(streaming && !hasAnswer);
  const charCount = thinking.trim().length;

  return (
    <div className="overflow-hidden rounded-lg border border-border/70 bg-muted/30">
      <button
        type="button"
        onClick={() => setManualOpen(!isOpen)}
        className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-[11.5px] text-muted-foreground transition-colors hover:bg-accent/35 hover:text-foreground"
      >
        {streaming && !hasAnswer ? (
          <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin text-primary" />
        ) : (
          <Brain className="h-3.5 w-3.5 shrink-0 text-primary/80" />
        )}
        <span className="font-medium">
          {streaming && !hasAnswer ? '正在深度思考…' : '思考过程'}
        </span>
        {charCount > 0 && (
          <span className="font-mono text-[10px] text-muted-foreground/75">
            {charCount} 字
          </span>
        )}
        <span className="ml-auto">
          {isOpen ? <ChevronDown className="h-3.5 w-3.5" /> : <ChevronRight className="h-3.5 w-3.5" />}
        </span>
      </button>
      {isOpen && (
        <div className="max-h-56 overflow-y-auto border-t border-border/55 bg-background/40 px-3 py-2 font-mono text-[11.5px] leading-relaxed text-muted-foreground whitespace-pre-wrap break-words">
          {thinking}
        </div>
      )}
    </div>
  );
}
