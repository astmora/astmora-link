import * as React from 'react';
import { ChevronDown, ChevronUp, Plus, X, Zap } from 'lucide-react';
import { formatOpsError, opsApi, type OpsSnippet } from '../../lib/opsApi';
import {
  extractSnippetVars,
  renderSnippetTemplate,
  type SnippetVarSpec,
} from '../SshTerminalUtils';
import { Button } from '../ui/button';
import { Dialog } from '../ui/dialog';
import { Input, Label, Select } from '../ui/input';
import { STARTER_SNIPPETS, VIRTUAL_KEYS } from './types';

export interface SshVirtualKeysBarProps {
  onSendRawSeq: (seq: string) => void;
}

export const SshVirtualKeysBar = React.memo(function SshVirtualKeysBar({
  onSendRawSeq,
}: SshVirtualKeysBarProps) {
  return (
    <div className="flex items-center gap-1 overflow-x-auto border-t bg-card px-2 py-1 text-[11px]">
      {VIRTUAL_KEYS.map((vk) => (
        <button
          key={vk.label}
          type="button"
          onPointerDown={(e) => {
            e.preventDefault();
            onSendRawSeq(vk.seq);
          }}
          className="shrink-0 touch-manipulation rounded border border-border bg-muted/60 px-2.5 py-1.5 font-mono font-medium hover:bg-accent active:bg-accent sm:px-2 sm:py-0.5"
        >
          {vk.label}
        </button>
      ))}
    </div>
  );
});

export interface SshSnippetsAndExecPaneProps {
  accessKey: string;
  collapsed?: boolean;
  onToggleCollapsed?: () => void;
  onSendCommand: (cmd: string) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

export function SshSnippetsAndExecPane({
  accessKey,
  collapsed = false,
  onToggleCollapsed,
  onSendCommand,
  onNotify,
}: SshSnippetsAndExecPaneProps) {
  const [cloudSnippets, setCloudSnippets] = React.useState<OpsSnippet[]>([]);
  const [snippetCategory, setSnippetCategory] = React.useState('全部');
  const [addSnippetOpen, setAddSnippetOpen] = React.useState(false);
  const [snippetName, setSnippetName] = React.useState('');
  const [snippetCatInput, setSnippetCatInput] = React.useState('常用');
  const [snippetCmd, setSnippetCmd] = React.useState('');
  const [snippetDesc, setSnippetDesc] = React.useState('');
  const [paramPrompt, setParamPrompt] = React.useState<{
    title: string;
    template: string;
    vars: SnippetVarSpec[];
    values: Record<string, string>;
  } | null>(null);

  React.useEffect(() => {
    if (!accessKey.trim()) return;
    let cancelled = false;
    void opsApi
      .listSnippets(accessKey)
      .then((list) => {
        if (!cancelled) setCloudSnippets(list);
      })
      .catch(() => {
        // ignore
      });
    return () => {
      cancelled = true;
    };
  }, [accessKey]);

  const triggerSnippet = (title: string, template: string) => {
    const vars = extractSnippetVars(template);
    if (vars.length === 0) {
      onSendCommand(template);
      return;
    }
    const initVals: Record<string, string> = {};
    for (const v of vars) initVals[v.name] = v.defaultValue;
    setParamPrompt({ title, template, vars, values: initVals });
  };

  const handleAddCloudSnippet = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!snippetName.trim() || !snippetCmd.trim()) return;
    try {
      const created = await opsApi.createSnippet(accessKey, {
        name: snippetName.trim(),
        category: snippetCatInput.trim() || '常用',
        command: snippetCmd.trim(),
        description: snippetDesc.trim(),
      });
      setCloudSnippets((prev) => [created, ...prev]);
      setSnippetName('');
      setSnippetCmd('');
      setSnippetDesc('');
      setAddSnippetOpen(false);
      onNotify(`已保存云端指令「${created.name}」`);
    } catch (err) {
      onNotify(`保存失败: ${formatOpsError(err)}`, 'error');
    }
  };

  const handleDeleteCloudSnippet = async (id: string) => {
    try {
      await opsApi.deleteSnippet(accessKey, id);
      setCloudSnippets((prev) => prev.filter((s) => s.id !== id));
    } catch (err) {
      onNotify(`删除失败: ${formatOpsError(err)}`, 'error');
    }
  };

  const displayedSnippets = React.useMemo(() => {
    const list =
      cloudSnippets.length > 0
        ? cloudSnippets.map((s) => ({
            id: s.id,
            name: s.name,
            category: s.category || '常用',
            command: s.command,
            description: s.description,
            isCloud: true,
          }))
        : STARTER_SNIPPETS.map((s, i) => ({
            id: `starter-${i}`,
            ...s,
            isCloud: false,
          }));
    if (snippetCategory === '全部') return list;
    return list.filter((s) => s.category === snippetCategory);
  }, [cloudSnippets, snippetCategory]);

  const snippetCategories = React.useMemo(() => {
    const base = cloudSnippets.length > 0 ? cloudSnippets : STARTER_SNIPPETS;
    return ['全部', ...Array.from(new Set(base.map((s) => s.category || '常用')))];
  }, [cloudSnippets]);

  return (
    <>
      {collapsed ? (
        <div className="flex items-center justify-between border-t border-border/70 bg-card/70 px-2.5 py-0.5 text-[11px] text-muted-foreground">
          <button
            type="button"
            onClick={onToggleCollapsed}
            className="inline-flex items-center gap-1 hover:text-foreground"
            title="展开底部快捷指令栏"
          >
            <Zap className="h-3 w-3 text-amber-500" />
            <span>快捷指令 ({displayedSnippets.length})</span>
            <ChevronUp className="h-3 w-3" />
          </button>
        </div>
      ) : (
        <div className="flex items-center gap-1.5 border-t border-border/70 bg-card/85 px-2.5 py-1.5 text-[11.5px]">
          <Zap className="h-3.5 w-3.5 shrink-0 text-amber-500" />
          {snippetCategories.length > 2 && (
            <Select
              value={snippetCategory}
              onChange={(e) => setSnippetCategory(e.target.value)}
              className="h-6 w-[68px] shrink-0 px-1.5 text-[11px]"
            >
              {snippetCategories.map((c) => (
                <option key={c} value={c}>
                  {c}
                </option>
              ))}
            </Select>
          )}
          <div className="no-scrollbar flex min-w-0 flex-1 items-center gap-1.5 overflow-x-auto">
            {displayedSnippets.map((sn) => {
              const hasVars = extractSnippetVars(sn.command).length > 0;
              return (
                <span
                  key={sn.id}
                  className="group inline-flex shrink-0 items-center rounded-md border border-border/75 bg-muted/45 text-[11.5px] transition-colors hover:border-border"
                >
                  <button
                    type="button"
                    onClick={() => triggerSnippet(sn.name, sn.command)}
                    className="flex items-center gap-1 px-2 py-0.5 text-foreground/90 hover:bg-accent"
                    title={`${sn.description ? `${sn.description}\n` : ''}${sn.command}`}
                  >
                    <span>{sn.name}</span>
                    {hasVars && (
                      <span className="rounded bg-sky-500/15 px-1 font-mono text-[10px] text-sky-400">
                        参数
                      </span>
                    )}
                  </button>
                  {sn.isCloud && (
                    <button
                      type="button"
                      onClick={() => void handleDeleteCloudSnippet(sn.id)}
                      className="hidden pr-1 text-muted-foreground hover:text-destructive group-hover:inline-flex"
                      title="删除云端指令"
                    >
                      <X className="h-3 w-3" />
                    </button>
                  )}
                </span>
              );
            })}
            <button
              type="button"
              onClick={() => setAddSnippetOpen(true)}
              className="inline-flex shrink-0 items-center gap-0.5 rounded-md border border-dashed border-border/80 px-2 py-0.5 text-[11px] text-muted-foreground hover:border-foreground/40 hover:text-foreground"
              title="新增云端同步快捷指令（支持 {{变量:默认值}}）"
            >
              <Plus className="h-3 w-3" />
              云端指令
            </button>
          </div>
          {onToggleCollapsed && (
            <button
              type="button"
              onClick={onToggleCollapsed}
              className="shrink-0 rounded p-1 text-muted-foreground transition-colors hover:bg-muted hover:text-foreground"
              title="收起快捷指令栏以腾出更多终端视野"
            >
              <ChevronDown className="h-3.5 w-3.5" />
            </button>
          )}
        </div>
      )}

      {/* Parameterized Snippet Variable Prompt Dialog */}
      <Dialog
        open={Boolean(paramPrompt)}
        onOpenChange={(open) => !open && setParamPrompt(null)}
        title={paramPrompt ? `参数化指令 · ${paramPrompt.title}` : '填写参数'}
        className="max-w-md"
      >
        {paramPrompt && (
          <form
            onSubmit={(e) => {
              e.preventDefault();
              const rendered = renderSnippetTemplate(paramPrompt.template, paramPrompt.values);
              setParamPrompt(null);
              onSendCommand(rendered);
            }}
            className="space-y-3 text-xs"
          >
            {paramPrompt.vars.map((v, idx) => (
              <div key={v.name} className="space-y-1">
                <Label className="font-mono text-xs">{v.name}</Label>
                <Input
                  autoFocus={idx === 0}
                  value={paramPrompt.values[v.name] ?? ''}
                  onChange={(e) =>
                    setParamPrompt((prev) =>
                      prev
                        ? { ...prev, values: { ...prev.values, [v.name]: e.target.value } }
                        : prev,
                    )
                  }
                  placeholder={v.defaultValue || `输入 ${v.name}`}
                  className="h-8 font-mono text-xs"
                  required
                />
              </div>
            ))}
            <div className="rounded-md bg-muted/50 p-2 font-mono text-[11px] text-foreground">
              {renderSnippetTemplate(paramPrompt.template, paramPrompt.values)}
            </div>
            <div className="flex justify-end gap-2">
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-8 text-xs"
                onClick={() => setParamPrompt(null)}
              >
                取消
              </Button>
              <Button type="submit" size="sm" className="h-8 text-xs">
                执行命令
              </Button>
            </div>
          </form>
        )}
      </Dialog>

      {/* Add Cloud Parameterized Snippet Dialog */}
      <Dialog
        open={addSnippetOpen}
        onOpenChange={setAddSnippetOpen}
        title="新增云端快捷指令"
        description="保存到服务端数据库，跨设备同步；支持 {{变量名}} 或 {{变量名:默认值}} 占位符"
        className="max-w-md"
      >
        <form onSubmit={handleAddCloudSnippet} className="space-y-3 text-xs">
          <div className="grid gap-3 sm:grid-cols-2">
            <div className="space-y-1">
              <Label className="text-xs">指令名称</Label>
              <Input
                autoFocus
                value={snippetName}
                onChange={(e) => setSnippetName(e.target.value)}
                placeholder="如：追踪容器日志"
                className="h-8 text-xs"
                required
              />
            </div>
            <div className="space-y-1">
              <Label className="text-xs">分组标签</Label>
              <Input
                value={snippetCatInput}
                onChange={(e) => setSnippetCatInput(e.target.value)}
                placeholder="常用 / 排查 / Docker"
                className="h-8 text-xs"
              />
            </div>
          </div>
          <div className="space-y-1">
            <Label className="text-xs">命令模板（支持 {'{{var:default}}'}）</Label>
            <Input
              value={snippetCmd}
              onChange={(e) => setSnippetCmd(e.target.value)}
              placeholder="docker logs --tail {{lines:100}} -f {{container}}"
              className="h-8 font-mono text-xs"
              required
            />
          </div>
          <div className="space-y-1">
            <Label className="text-xs">说明（可选）</Label>
            <Input
              value={snippetDesc}
              onChange={(e) => setSnippetDesc(e.target.value)}
              placeholder="简短备注"
              className="h-8 text-xs"
            />
          </div>
          <div className="flex justify-end gap-2">
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-8 text-xs"
              onClick={() => setAddSnippetOpen(false)}
            >
              取消
            </Button>
            <Button type="submit" size="sm" className="h-8 text-xs">
              保存到云端
            </Button>
          </div>
        </form>
      </Dialog>
    </>
  );
}
