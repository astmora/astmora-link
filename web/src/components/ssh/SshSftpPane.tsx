import * as React from 'react';
import {
  Archive,
  ArrowUp,
  Bookmark,
  Check,
  Copy,
  Download,
  Eye,
  EyeOff,
  FileCode2,
  FilePlus2,
  Folder,
  FolderOpen,
  FolderPlus,
  FolderUp,
  Link,
  Loader2,
  Maximize2,
  Minimize2,
  PackageOpen,
  Pencil,
  RefreshCw,
  Save,
  ScrollText,
  Search,
  Star,
  Terminal as TerminalIcon,
  Trash2,
  Upload,
  X,
} from 'lucide-react';
import {
  OpsApiError,
  buildSftpDownloadUrl,
  formatOpsError,
  opsApi,
  type SftpDirListing,
  type SftpEntry,
} from '../../lib/opsApi';
import { cn } from '../../lib/utils';
import { CodeFileEditor } from '../CodeFileEditor';
import {
  collectDroppedUploadItems,
  resolveRemoteCdPath,
  type DroppedUploadItem,
} from '../SshTerminalUtils';
import { Badge } from '../ui/badge';
import { Button } from '../ui/button';
import { Dialog } from '../ui/dialog';
import { Input, Label } from '../ui/input';
import {
  formatBytes,
  formatUnixTime,
  isExtractableArchive,
  joinRemotePath,
  loadBookmarks,
  parentDir,
  shellEscapeSingle,
  type EditorFileState,
} from './types';

export interface SshSftpPaneHandle {
  reload: (targetPath?: string) => void;
  handleTerminalCwdChange: (newCwd: string) => void;
  handleTypedCd: (targetArg: string) => void;
  isEditorOpen: () => boolean;
}

export interface SshSftpPaneProps {
  accessKey: string;
  assetId: string;
  visible: boolean;
  configLoaded: boolean;
  configured: boolean;
  followCwd: boolean;
  onToggleFollowCwd: () => void;
  onSendCommand: (cmd: string) => void;
  onEnsureTerminalVisible: () => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

function SftpCheckbox({
  checked,
  onChange,
  mutedUntilHover = false,
  ariaLabel,
}: {
  checked: boolean;
  onChange: (next: boolean) => void;
  mutedUntilHover?: boolean;
  ariaLabel?: string;
}) {
  return (
    <button
      type="button"
      role="checkbox"
      aria-checked={checked}
      aria-label={ariaLabel}
      onClick={(e) => {
        e.stopPropagation();
        onChange(!checked);
      }}
      className={cn(
        'inline-flex h-3.5 w-3.5 shrink-0 items-center justify-center rounded-[3px] border transition-all focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-primary',
        checked
          ? 'border-primary bg-primary text-primary-foreground opacity-100'
          : cn(
              'border-border/80 bg-background/40 hover:border-primary/70 hover:bg-primary/10',
              mutedUntilHover ? 'opacity-40 group-hover:opacity-100' : 'opacity-85',
            ),
      )}
    >
      {checked && <Check className="h-2.5 w-2.5 stroke-[3]" />}
    </button>
  );
}

export const SshSftpPane = React.forwardRef<SshSftpPaneHandle, SshSftpPaneProps>(
  function SshSftpPane(
    {
      accessKey,
      assetId,
      visible,
      configLoaded,
      configured,
      followCwd,
      onToggleFollowCwd,
      onSendCommand,
      onEnsureTerminalVisible,
      onNotify,
    },
    ref,
  ) {
    // SFTP state (with bookmarks, folder upload, multi-select archive, extract, follow-CWD)
    const [sftpListing, setSftpListing] = React.useState<SftpDirListing | null>(null);
    const [sftpLoading, setSftpLoading] = React.useState(false);
    const [sftpError, setSftpError] = React.useState('');
    const [sftpPathInput, setSftpPathInput] = React.useState('');
    const [editingPath, setEditingPath] = React.useState(false);
    const [sftpFilter, setSftpFilter] = React.useState('');
    const [showHidden, setShowHidden] = React.useState(false);
    const [sftpDragActive, setSftpDragActive] = React.useState(false);
    const [bookmarks, setBookmarks] = React.useState<string[]>(() => loadBookmarks(assetId));
    const [selectedPaths, setSelectedPaths] = React.useState<string[]>([]);
    const [archiving, setArchiving] = React.useState(false);
    const [uploadState, setUploadState] = React.useState<{
      name: string;
      pct: number;
      loaded: number;
      totalBytes: number;
      idx: number;
      total: number;
    } | null>(null);
    const uploadControllerRef = React.useRef<AbortController | null>(null);
    const uploadInputRef = React.useRef<HTMLInputElement | null>(null);
    const folderUploadInputRef = React.useRef<HTMLInputElement | null>(null);
    const lastFollowedCwdRef = React.useRef<string>('');

    // SFTP online syntax-highlighted editor
    const [editorFile, setEditorFile] = React.useState<EditorFileState | null>(null);
    const editorOpenRef = React.useRef(false);
    editorOpenRef.current = Boolean(editorFile);

    // SFTP dialogs
    const [mkdirOpen, setMkdirOpen] = React.useState(false);
    const [mkdirName, setMkdirName] = React.useState('');
    const [newFileOpen, setNewFileOpen] = React.useState(false);
    const [newFileName, setNewFileName] = React.useState('');
    const [renameTarget, setRenameTarget] = React.useState<SftpEntry | null>(null);
    const [renameName, setRenameName] = React.useState('');
    const [chmodTarget, setChmodTarget] = React.useState<SftpEntry | null>(null);
    const [chmodMode, setChmodMode] = React.useState('644');

    React.useEffect(() => {
      setBookmarks(loadBookmarks(assetId));
    }, [assetId]);

    const loadSftp = React.useCallback(
      async (targetPath?: string) => {
        setSftpLoading(true);
        setSftpError('');
        try {
          const listing = await opsApi.sftpList(accessKey, assetId, targetPath);
          setSftpListing(listing);
          setSftpPathInput(listing.cwd);
          setSelectedPaths([]);
        } catch (err) {
          setSftpError(formatOpsError(err));
        } finally {
          setSftpLoading(false);
        }
      },
      [accessKey, assetId],
    );

    React.useEffect(() => {
      if (!configLoaded || !configured || !visible) return;
      if (!sftpListing && !sftpLoading) {
        void loadSftp();
      }
    }, [visible, configLoaded, configured]);

    const handleTerminalCwdChange = React.useCallback(
      (newCwd: string) => {
        if (!followCwd || !newCwd.startsWith('/')) return;
        if (newCwd === lastFollowedCwdRef.current || newCwd === sftpListing?.cwd) return;
        lastFollowedCwdRef.current = newCwd;
        if (visible) {
          void loadSftp(newCwd);
        }
      },
      [followCwd, sftpListing?.cwd, visible, loadSftp],
    );

    const handleTypedCd = React.useCallback(
      (targetArg: string) => {
        if (!followCwd || !sftpListing?.cwd) return;
        if (targetArg.trim() === '~') {
          window.setTimeout(() => {
            if (visible) {
              lastFollowedCwdRef.current = '';
              void loadSftp();
            }
          }, 280);
          return;
        }
        const resolved = resolveRemoteCdPath(sftpListing.cwd, targetArg);
        if (resolved && resolved !== sftpListing.cwd) {
          window.setTimeout(() => {
            handleTerminalCwdChange(resolved);
          }, 280);
        }
      },
      [followCwd, sftpListing?.cwd, visible, loadSftp, handleTerminalCwdChange],
    );

    React.useImperativeHandle(
      ref,
      () => ({
        reload: (targetPath?: string) => {
          void loadSftp(targetPath);
        },
        handleTerminalCwdChange,
        handleTypedCd,
        isEditorOpen: () => editorOpenRef.current,
      }),
      [loadSftp, handleTerminalCwdChange, handleTypedCd],
    );

    const toggleBookmark = (path: string) => {
      setBookmarks((prev) => {
        const exists = prev.includes(path);
        const next = exists ? prev.filter((p) => p !== path) : [path, ...prev].slice(0, 12);
        localStorage.setItem(`moralink_sftp_bm_${assetId}`, JSON.stringify(next));
        onNotify(exists ? `已取消收藏 ${path}` : `已收藏常用路径 ${path}`);
        return next;
      });
    };

    const handleOpenFile = async (entry: SftpEntry) => {
      if (entry.kind === 'dir') {
        await loadSftp(entry.path);
        return;
      }
      try {
        const data = await opsApi.sftpRead(accessKey, assetId, entry.path);
        if (data.isBinary) {
          onNotify('此文件为二进制格式，请点击下载按钮保存本地', 'error');
          return;
        }
        setEditorFile({
          path: data.path,
          content: data.content ?? '',
          dirty: false,
          saving: false,
          fullscreen: false,
        });
      } catch (err) {
        onNotify(`读取文件失败: ${formatOpsError(err)}`, 'error');
      }
    };

    const handleSaveFile = async () => {
      if (!editorFile) return;
      setEditorFile((prev) => (prev ? { ...prev, saving: true } : prev));
      try {
        await opsApi.sftpWrite(accessKey, assetId, editorFile.path, editorFile.content);
        setEditorFile((prev) => (prev ? { ...prev, dirty: false, saving: false } : prev));
        onNotify(`已保存 ${editorFile.path}`);
        await loadSftp(sftpListing?.cwd);
      } catch (err) {
        setEditorFile((prev) => (prev ? { ...prev, saving: false } : prev));
        onNotify(`保存失败: ${formatOpsError(err)}`, 'error');
      }
    };

    const handleCreateFile = async (e: React.FormEvent) => {
      e.preventDefault();
      if (!newFileName.trim() || !sftpListing) return;
      const target = newFileName.startsWith('/')
        ? newFileName.trim()
        : joinRemotePath(sftpListing.cwd, newFileName.trim());
      try {
        await opsApi.sftpWrite(accessKey, assetId, target, '');
        setNewFileOpen(false);
        setNewFileName('');
        onNotify(`已创建文件 ${target}`);
        await loadSftp(sftpListing.cwd);
        setEditorFile({ path: target, content: '', dirty: false, saving: false, fullscreen: false });
      } catch (err) {
        onNotify(`新建文件失败: ${formatOpsError(err)}`, 'error');
      }
    };

    const handleUploadDroppedItems = async (items: DroppedUploadItem[]) => {
      if (!items.length) return;
      if (!sftpListing) {
        onNotify('请先连接并加载目标 SFTP 目录后再上传', 'error');
        if (uploadInputRef.current) uploadInputRef.current.value = '';
        if (folderUploadInputRef.current) folderUploadInputRef.current.value = '';
        return;
      }
      const createdDirs = new Set<string>();
      const controller = new AbortController();
      uploadControllerRef.current = controller;
      let uploadedCount = 0;
      let currentName = '';
      try {
        for (let i = 0; i < items.length; i++) {
          if (controller.signal.aborted) {
            throw new OpsApiError(0, 'ABORTED', '已取消上传');
          }
          const { file, relativePath } = items[i];
          const cleanRel = relativePath.replace(/\\/g, '/').replace(/^\/+/, '');
          const segments = cleanRel.split('/').filter(Boolean);
          if (segments.length === 0) continue;
          currentName = cleanRel;
          // Ensure nested parent directories exist for folder uploads
          if (segments.length > 1) {
            let cur = sftpListing.cwd;
            for (let d = 0; d < segments.length - 1; d++) {
              cur = joinRemotePath(cur, segments[d]);
              if (!createdDirs.has(cur)) {
                try {
                  await opsApi.sftpMkdir(accessKey, assetId, cur);
                } catch {
                  // directory may already exist
                }
                createdDirs.add(cur);
              }
            }
          }
          const remotePath = joinRemotePath(sftpListing.cwd, cleanRel);
          setUploadState({
            name: cleanRel,
            pct: 0,
            loaded: 0,
            totalBytes: file.size,
            idx: i + 1,
            total: items.length,
          });
          await opsApi.sftpUpload(accessKey, assetId, remotePath, file, {
            signal: controller.signal,
            onProgress: (pct) => {
              setUploadState((prev) => (prev ? { ...prev, pct } : prev));
            },
            onBytes: (loaded, totalBytes) => {
              setUploadState((prev) => (prev ? { ...prev, loaded, totalBytes } : prev));
            },
          });
          uploadedCount += 1;
        }
        onNotify(
          `已上传 ${uploadedCount} 个文件${createdDirs.size > 0 ? `（含 ${createdDirs.size} 个子目录）` : ''}`,
        );
      } catch (err) {
        if ((err instanceof OpsApiError && err.code === 'ABORTED') || controller.signal.aborted) {
          onNotify(`已取消上传${uploadedCount > 0 ? `（已完成 ${uploadedCount} 个文件）` : ''}`);
        } else {
          onNotify(
            `${currentName ? `上传「${currentName}」失败: ` : '上传失败: '}${formatOpsError(err)}`,
            'error',
          );
        }
      } finally {
        uploadControllerRef.current = null;
        setUploadState(null);
        if (uploadInputRef.current) uploadInputRef.current.value = '';
        if (folderUploadInputRef.current) folderUploadInputRef.current.value = '';
        if (uploadedCount > 0) {
          await loadSftp(sftpListing.cwd);
        }
      }
    };

    const handleUploadFileList = async (files: FileList | null) => {
      if (!files || files.length === 0) return;
      const items: DroppedUploadItem[] = Array.from(files).map((f) => ({
        file: f,
        relativePath: (f as File & { webkitRelativePath?: string }).webkitRelativePath || f.name,
      }));
      await handleUploadDroppedItems(items);
    };

    const handleBatchArchiveDownload = async (pathsToDownload: string[]) => {
      if (pathsToDownload.length === 0) return;
      setArchiving(true);
      try {
        const filename = await opsApi.sftpDownloadArchive(accessKey, assetId, pathsToDownload);
        onNotify(`已打包下载 ${filename}`);
      } catch (err) {
        onNotify(`打包下载失败: ${formatOpsError(err)}`, 'error');
      } finally {
        setArchiving(false);
      }
    };

    const handleExtractArchive = async (entry: SftpEntry) => {
      if (!sftpListing) return;
      try {
        const res = await opsApi.sftpExtract(accessKey, assetId, entry.path, sftpListing.cwd);
        onNotify(res.message);
        await loadSftp(sftpListing.cwd);
      } catch (err) {
        onNotify(formatOpsError(err), 'error');
      }
    };

    const handleMkdir = async (e: React.FormEvent) => {
      e.preventDefault();
      if (!mkdirName.trim() || !sftpListing) return;
      const target = mkdirName.startsWith('/')
        ? mkdirName.trim()
        : joinRemotePath(sftpListing.cwd, mkdirName.trim());
      try {
        await opsApi.sftpMkdir(accessKey, assetId, target);
        setMkdirOpen(false);
        setMkdirName('');
        onNotify(`已创建目录 ${target}`);
        await loadSftp(sftpListing.cwd);
      } catch (err) {
        onNotify(`创建目录失败: ${formatOpsError(err)}`, 'error');
      }
    };

    const handleRename = async (e: React.FormEvent) => {
      e.preventDefault();
      if (!renameTarget || !renameName.trim() || !sftpListing) return;
      const newPath = renameName.startsWith('/')
        ? renameName.trim()
        : joinRemotePath(parentDir(renameTarget.path), renameName.trim());
      try {
        await opsApi.sftpRename(accessKey, assetId, renameTarget.path, newPath);
        setRenameTarget(null);
        onNotify(`已重命名为 ${renameName.trim()}`);
        await loadSftp(sftpListing.cwd);
      } catch (err) {
        onNotify(`重命名失败: ${formatOpsError(err)}`, 'error');
      }
    };

    const handleChmod = async (e: React.FormEvent) => {
      e.preventDefault();
      if (!chmodTarget || !chmodMode.trim() || !sftpListing) return;
      try {
        await opsApi.sftpChmod(accessKey, assetId, chmodTarget.path, chmodMode.trim());
        setChmodTarget(null);
        onNotify(`已更新权限 ${chmodMode.trim()}`);
        await loadSftp(sftpListing.cwd);
      } catch (err) {
        onNotify(`修改权限失败: ${formatOpsError(err)}`, 'error');
      }
    };

    const handleDeleteEntry = async (entry: SftpEntry) => {
      const label =
        entry.kind === 'dir' ? `目录（含全部子内容）「${entry.name}」` : `文件「${entry.name}」`;
      if (!window.confirm(`确定删除远端${label}？此操作不可撤销。`)) return;
      try {
        await opsApi.sftpDelete(accessKey, assetId, entry.path, entry.kind === 'dir');
        onNotify(`已删除 ${entry.name}`);
        await loadSftp(sftpListing?.cwd);
      } catch (err) {
        onNotify(`删除失败: ${formatOpsError(err)}`, 'error');
      }
    };

    const filteredEntries = React.useMemo(() => {
      const all = sftpListing?.entries ?? [];
      const q = sftpFilter.trim().toLowerCase();
      return all.filter((e) => {
        if (!showHidden && e.name.startsWith('.')) return false;
        if (q && !e.name.toLowerCase().includes(q)) return false;
        return true;
      });
    }, [sftpListing, sftpFilter, showHidden]);

    const breadcrumbs = React.useMemo(() => {
      const cwd = sftpListing?.cwd || '/';
      return cwd.split('/').filter(Boolean);
    }, [sftpListing?.cwd]);

    return (
      <>
        {visible && (
          <div
            onDragOver={(e) => {
              e.preventDefault();
              setSftpDragActive(true);
            }}
            onDragLeave={(e) => {
              if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
                setSftpDragActive(false);
              }
            }}
            onDrop={(e) => {
              e.preventDefault();
              setSftpDragActive(false);
              if (e.dataTransfer) {
                void collectDroppedUploadItems(e.dataTransfer).then((items) => {
                  if (items.length > 0) void handleUploadDroppedItems(items);
                });
              }
            }}
            className={cn(
              'flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-background transition-colors',
              sftpDragActive && 'bg-primary/5 ring-2 ring-inset ring-primary',
            )}
          >
            {/* SFTP Header Controls */}
            <div className="space-y-1.5 border-b bg-muted/20 px-2.5 py-2 text-xs">
              <div className="flex flex-wrap items-center justify-between gap-1">
                <div className="flex items-center gap-1.5 font-medium">
                  <FolderOpen className="h-3.5 w-3.5 text-amber-500" />
                  <span>SFTP</span>
                  {sftpDragActive && (
                    <Badge variant="success" className="text-[10px]">
                      松开上传文件 / 整个文件夹
                    </Badge>
                  )}
                </div>
                <div className="flex flex-wrap items-center gap-0.5">
                  <Button
                    type="button"
                    size="sm"
                    variant={followCwd ? 'secondary' : 'ghost'}
                    className="h-6 px-1.5 text-[10px]"
                    onClick={onToggleFollowCwd}
                    title="终端 cd 切换目录时自动同步刷新 SFTP"
                  >
                    <Link className={cn('h-3 w-3', followCwd && 'text-emerald-500')} />
                    跟随
                  </Button>
                  <Button
                    type="button"
                    size="icon"
                    variant="ghost"
                    className="h-6 w-6"
                    disabled={!sftpListing}
                    onClick={() => sftpListing && toggleBookmark(sftpListing.cwd)}
                    title="收藏/取消收藏当前目录到书签"
                  >
                    <Star
                      className={cn(
                        'h-3 w-3',
                        sftpListing && bookmarks.includes(sftpListing.cwd)
                          ? 'fill-amber-400 text-amber-400'
                          : 'text-muted-foreground',
                      )}
                    />
                  </Button>
                  <Button
                    type="button"
                    size="icon"
                    variant="ghost"
                    className="h-6 w-6"
                    disabled={!sftpListing || sftpListing.cwd === '/' || sftpLoading}
                    onClick={() => sftpListing && void loadSftp(parentDir(sftpListing.cwd))}
                    title="返回上级目录"
                  >
                    <ArrowUp className="h-3.5 w-3.5" />
                  </Button>
                  <Button
                    type="button"
                    size="icon"
                    variant="ghost"
                    className="h-6 w-6"
                    disabled={sftpLoading}
                    onClick={() => void loadSftp(sftpListing?.cwd)}
                    title="刷新目录"
                  >
                    <RefreshCw className={cn('h-3 w-3', sftpLoading && 'animate-spin')} />
                  </Button>
                  <Button
                    type="button"
                    size="icon"
                    variant={showHidden ? 'secondary' : 'ghost'}
                    className="h-6 w-6"
                    onClick={() => setShowHidden((v) => !v)}
                    title="显示/隐藏以 . 开头的隐藏文件"
                  >
                    {showHidden ? <Eye className="h-3 w-3" /> : <EyeOff className="h-3 w-3" />}
                  </Button>
                  <Button
                    type="button"
                    size="icon"
                    variant="ghost"
                    className="h-6 w-6"
                    disabled={!sftpListing}
                    onClick={() => {
                      setNewFileName('');
                      setNewFileOpen(true);
                    }}
                    title="新建空白文件并编辑"
                  >
                    <FilePlus2 className="h-3.5 w-3.5" />
                  </Button>
                  <Button
                    type="button"
                    size="icon"
                    variant="ghost"
                    className="h-6 w-6"
                    disabled={!sftpListing}
                    onClick={() => {
                      setMkdirName('');
                      setMkdirOpen(true);
                    }}
                    title="新建目录"
                  >
                    <FolderPlus className="h-3.5 w-3.5" />
                  </Button>
                  <Button
                    type="button"
                    size="icon"
                    variant="ghost"
                    className="h-6 w-6"
                    disabled={!sftpListing || Boolean(uploadState)}
                    onClick={() => uploadInputRef.current?.click()}
                    title="上传文件"
                  >
                    {uploadState ? (
                      <Loader2 className="h-3.5 w-3.5 animate-spin" />
                    ) : (
                      <Upload className="h-3.5 w-3.5" />
                    )}
                  </Button>
                  <Button
                    type="button"
                    size="icon"
                    variant="ghost"
                    className="h-6 w-6"
                    disabled={!sftpListing || Boolean(uploadState)}
                    onClick={() => folderUploadInputRef.current?.click()}
                    title="上传整个本地文件夹（递归创建目录）"
                  >
                    <FolderUp className="h-3.5 w-3.5" />
                  </Button>
                  <input
                    ref={uploadInputRef}
                    type="file"
                    multiple
                    className="hidden"
                    onChange={(e) => void handleUploadFileList(e.target.files)}
                  />
                  <input
                    ref={folderUploadInputRef}
                    type="file"
                    multiple
                    // @ts-expect-error webkitdirectory is supported in Chromium/WebKit/Firefox
                    webkitdirectory=""
                    className="hidden"
                    onChange={(e) => void handleUploadFileList(e.target.files)}
                  />
                  {sftpListing && (
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      className="h-6 px-1.5 text-[10.5px]"
                      onClick={() => onSendCommand(`cd ${shellEscapeSingle(sftpListing.cwd)}`)}
                      title="在当前终端执行 cd 到此目录"
                    >
                      <TerminalIcon className="h-3 w-3" />
                      进入
                    </Button>
                  )}
                </div>
              </div>

              {/* Unified Clickable Breadcrumbs + Inline Editable Path Bar */}
              {editingPath ? (
                <form
                  className="flex items-center gap-1"
                  onSubmit={(e) => {
                    e.preventDefault();
                    setEditingPath(false);
                    void loadSftp(sftpPathInput);
                  }}
                >
                  <Input
                    autoFocus
                    value={sftpPathInput}
                    onChange={(e) => setSftpPathInput(e.target.value)}
                    onBlur={() => setEditingPath(false)}
                    onKeyDown={(e) => {
                      if (e.key === 'Escape') {
                        setSftpPathInput(sftpListing?.cwd || '/');
                        setEditingPath(false);
                      }
                    }}
                    placeholder="/root"
                    className="h-7 flex-1 font-mono text-[11.5px]"
                  />
                  <Button
                    type="submit"
                    size="sm"
                    variant="secondary"
                    onMouseDown={(e) => e.preventDefault()}
                    className="h-7 px-2.5 text-[11px]"
                  >
                    跳转
                  </Button>
                </form>
              ) : (
                <div
                  onClick={() => {
                    setSftpPathInput(sftpListing?.cwd || '/');
                    setEditingPath(true);
                  }}
                  title="点击空白处可直接输入路径跳转"
                  className="group/path flex min-h-[28px] cursor-text items-center justify-between gap-1 rounded-md border border-border/75 bg-background/55 px-2 py-0.5 font-mono text-[11.5px] text-muted-foreground transition-colors hover:border-border"
                >
                  <div className="no-scrollbar flex min-w-0 flex-1 items-center gap-0.5 overflow-x-auto">
                    <button
                      type="button"
                      onClick={(e) => {
                        e.stopPropagation();
                        void loadSftp('/');
                      }}
                      className="shrink-0 rounded px-1 py-0.5 text-foreground/85 hover:bg-muted hover:text-foreground"
                      title="根目录 /"
                    >
                      /
                    </button>
                    {breadcrumbs.map((seg, idx) => {
                      const full = `/${breadcrumbs.slice(0, idx + 1).join('/')}`;
                      const isLast = idx === breadcrumbs.length - 1;
                      return (
                        <React.Fragment key={full}>
                          {idx > 0 && <span className="shrink-0 opacity-45">/</span>}
                          <button
                            type="button"
                            onClick={(e) => {
                              e.stopPropagation();
                              void loadSftp(full);
                            }}
                            className={cn(
                              'shrink-0 rounded px-1 py-0.5 transition-colors hover:bg-muted hover:text-foreground',
                              isLast && 'font-medium text-foreground',
                            )}
                          >
                            {seg}
                          </button>
                        </React.Fragment>
                      );
                    })}
                  </div>
                  <Pencil className="h-3 w-3 shrink-0 opacity-35 transition-opacity group-hover/path:opacity-85" />
                </div>
              )}

              {/* Quick SFTP Bookmarks Strip */}
              {bookmarks.length > 0 && (
                <div className="no-scrollbar flex items-center gap-1 overflow-x-auto pt-0.5">
                  <Bookmark className="h-3 w-3 shrink-0 text-amber-500/80" />
                  {bookmarks.map((bm) => (
                    <button
                      key={bm}
                      type="button"
                      onClick={() => void loadSftp(bm)}
                      className={cn(
                        'shrink-0 rounded border px-1.5 py-0.5 font-mono text-[11px] transition-colors',
                        sftpListing?.cwd === bm
                          ? 'border-amber-500/50 bg-amber-500/10 text-foreground'
                          : 'border-border/70 bg-background/60 text-muted-foreground hover:text-foreground',
                      )}
                    >
                      {bm}
                    </button>
                  ))}
                </div>
              )}
            </div>

            {/* Batch Selection Bar */}
            {selectedPaths.length > 0 && (
              <div className="flex items-center justify-between gap-2 border-b bg-sky-500/10 px-2.5 py-1 text-[11px]">
                <span className="font-medium text-sky-700 dark:text-sky-300">
                  已选中 {selectedPaths.length} 项
                </span>
                <div className="flex items-center gap-1.5">
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-6 px-2 text-[10.5px]"
                    disabled={archiving}
                    onClick={() => void handleBatchArchiveDownload(selectedPaths)}
                  >
                    {archiving ? (
                      <Loader2 className="h-3 w-3 animate-spin" />
                    ) : (
                      <Archive className="h-3 w-3" />
                    )}
                    打包下载 (.tar.gz)
                  </Button>
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    className="h-6 px-1.5 text-[10.5px]"
                    onClick={() => setSelectedPaths([])}
                  >
                    清空
                  </Button>
                </div>
              </div>
            )}

            {/* Live Upload Progress Bar */}
            {uploadState && (
              <div className="border-b bg-primary/10 px-2.5 py-1.5 text-[11px]">
                <div className="flex items-center justify-between gap-2 font-mono">
                  <span className="min-w-0 truncate">
                    上传 ({uploadState.idx}/{uploadState.total}) {uploadState.name}
                  </span>
                  <div className="flex shrink-0 items-center gap-2">
                    <span className="text-[10.5px] text-muted-foreground">
                      {formatBytes(uploadState.loaded)} / {formatBytes(uploadState.totalBytes)}
                    </span>
                    <span className="font-medium">
                      {uploadState.pct >= 99 ? '正在写入远端…' : `${uploadState.pct}%`}
                    </span>
                    <button
                      type="button"
                      onClick={() => uploadControllerRef.current?.abort()}
                      className="inline-flex items-center gap-0.5 rounded border border-border/70 bg-background/80 px-1.5 py-0.5 text-[10px] font-sans text-muted-foreground transition-colors hover:border-destructive/50 hover:text-destructive"
                      title="取消上传"
                    >
                      <X className="h-2.5 w-2.5" />
                      取消
                    </button>
                  </div>
                </div>
                <div className="mt-1 h-1 w-full overflow-hidden rounded-full bg-muted">
                  <div
                    className="h-full bg-primary transition-all"
                    style={{ width: `${uploadState.pct}%` }}
                  />
                </div>
              </div>
            )}

            {/* Filter Bar */}
            <div className="flex items-center gap-1.5 border-b px-2.5 py-1">
              <Search className="h-3 w-3 text-muted-foreground" />
              <input
                value={sftpFilter}
                onChange={(e) => setSftpFilter(e.target.value)}
                placeholder="筛选文件（支持拖入本地文件或整个文件夹）…"
                className="w-full bg-transparent text-[11px] outline-none placeholder:text-muted-foreground/70"
              />
              {sftpListing && (
                <span className="shrink-0 font-mono text-[10px] text-muted-foreground">
                  {filteredEntries.length} 项
                </span>
              )}
            </div>

            {sftpError && (
              <div className="m-2 rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive">
                {sftpError}
              </div>
            )}

            {/* File Table */}
            <div className="min-h-0 flex-1 overflow-y-auto">
              {!sftpListing && !sftpLoading ? (
                <div className="flex h-full flex-col items-center justify-center gap-2 p-4 text-xs text-muted-foreground">
                  <Folder className="h-7 w-7 opacity-40" />
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-7 text-xs"
                    onClick={() => void loadSftp()}
                  >
                    加载 SFTP 目录
                  </Button>
                </div>
              ) : (
                <table className="w-full text-left text-[11px]">
                  <thead className="sticky top-0 z-10 border-b bg-muted/70 text-muted-foreground backdrop-blur">
                    <tr>
                      <th className="w-7 px-2 py-1.5">
                        <SftpCheckbox
                          checked={
                            filteredEntries.length > 0 &&
                            selectedPaths.length === filteredEntries.length
                          }
                          onChange={(next) =>
                            setSelectedPaths(next ? filteredEntries.map((x) => x.path) : [])
                          }
                          ariaLabel="全选文件"
                        />
                      </th>
                      <th className="px-1.5 py-1.5 font-medium">名称</th>
                      <th className="px-2 py-1.5 font-medium">权限</th>
                      <th className="px-2 py-1.5 text-right font-medium">大小</th>
                      <th className="hidden px-2 py-1.5 font-medium xl:table-cell">修改时间</th>
                      <th className="px-2 py-1.5 text-right font-medium">操作</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-border/45">
                    {filteredEntries.map((entry) => {
                      const checked = selectedPaths.includes(entry.path);
                      return (
                        <tr
                          key={entry.path}
                          className={cn(
                            'group transition-colors hover:bg-muted/45',
                            checked && 'bg-primary/[0.07]',
                          )}
                        >
                          <td className="px-2 py-1.5">
                            <SftpCheckbox
                              checked={checked}
                              mutedUntilHover={selectedPaths.length === 0}
                              onChange={(next) =>
                                setSelectedPaths((prev) =>
                                  next
                                    ? [...prev, entry.path]
                                    : prev.filter((p) => p !== entry.path),
                                )
                              }
                              ariaLabel={`选择 ${entry.name}`}
                            />
                          </td>
                          <td className="max-w-[190px] truncate px-1.5 py-1.5">
                            <button
                              type="button"
                              onClick={() => void handleOpenFile(entry)}
                              className="flex items-center gap-1.5 text-left hover:text-primary"
                              title={entry.path}
                            >
                              {entry.kind === 'dir' ? (
                                <Folder className="h-3.5 w-3.5 shrink-0 text-amber-500" />
                              ) : (
                                <FileCode2 className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
                              )}
                              <span className="truncate font-mono">{entry.name}</span>
                            </button>
                          </td>
                          <td className="whitespace-nowrap px-2 py-1.5 font-mono text-[10px] text-muted-foreground">
                            <button
                              type="button"
                              onClick={() => {
                                setChmodTarget(entry);
                                setChmodMode(
                                  ((entry.mode & 0o7777) || (entry.kind === 'dir' ? 0o755 : 0o644)).toString(8),
                                );
                              }}
                              className="rounded px-1 py-0.5 hover:bg-accent hover:text-primary"
                              title="点击修改权限 (chmod)"
                            >
                              {entry.permissions}
                            </button>
                          </td>
                          <td className="whitespace-nowrap px-2 py-1.5 text-right font-mono text-muted-foreground">
                            {entry.kind === 'dir' ? '-' : formatBytes(entry.size)}
                          </td>
                          <td className="hidden whitespace-nowrap px-2 py-1.5 font-mono text-[10px] text-muted-foreground xl:table-cell">
                            {formatUnixTime(entry.modifiedAt)}
                          </td>
                          <td className="whitespace-nowrap px-2 py-1.5 text-right">
                            <div className="inline-flex items-center gap-0.5">
                              <button
                                type="button"
                                onClick={() => {
                                  navigator.clipboard?.writeText(entry.path).catch(() => {});
                                  onNotify(`已复制路径 ${entry.path}`);
                                }}
                                className="rounded p-1 text-muted-foreground hover:bg-accent hover:text-foreground"
                                title="复制完整路径"
                              >
                                <Copy className="h-3 w-3" />
                              </button>
                              {entry.kind === 'dir' ? (
                                <button
                                  type="button"
                                  onClick={() => void handleBatchArchiveDownload([entry.path])}
                                  className="rounded p-1 text-muted-foreground hover:bg-accent hover:text-foreground"
                                  title="打包目录为 .tar.gz 下载"
                                >
                                  <Archive className="h-3 w-3" />
                                </button>
                              ) : (
                                <>
                                  {isExtractableArchive(entry.name) && (
                                    <button
                                      type="button"
                                      onClick={() => void handleExtractArchive(entry)}
                                      className="rounded p-1 text-amber-500 hover:bg-accent"
                                      title="在线解压到当前目录"
                                    >
                                      <PackageOpen className="h-3 w-3" />
                                    </button>
                                  )}
                                  <button
                                    type="button"
                                    onClick={() => {
                                      onEnsureTerminalVisible();
                                      onSendCommand(`tail -f ${shellEscapeSingle(entry.path)}`);
                                    }}
                                    className="rounded p-1 text-muted-foreground hover:bg-accent hover:text-foreground"
                                    title="在终端 tail -f 实时跟踪"
                                  >
                                    <ScrollText className="h-3 w-3" />
                                  </button>
                                  <a
                                    href={buildSftpDownloadUrl(accessKey, assetId, entry.path)}
                                    download={entry.name}
                                    className="rounded p-1 text-muted-foreground hover:bg-accent hover:text-foreground"
                                    title="下载"
                                  >
                                    <Download className="h-3 w-3" />
                                  </a>
                                </>
                              )}
                              <button
                                type="button"
                                onClick={() => {
                                  setRenameTarget(entry);
                                  setRenameName(entry.name);
                                }}
                                className="rounded p-1 text-muted-foreground hover:bg-accent hover:text-foreground"
                                title="重命名"
                              >
                                <Pencil className="h-3 w-3" />
                              </button>
                              <button
                                type="button"
                                onClick={() => void handleDeleteEntry(entry)}
                                className="rounded p-1 text-muted-foreground hover:bg-destructive/15 hover:text-destructive"
                                title="删除"
                              >
                                <Trash2 className="h-3 w-3" />
                              </button>
                            </div>
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              )}
            </div>
          </div>
        )}

        {/* Syntax-Highlighted Remote Code File Editor Dialog */}
        <Dialog
          open={Boolean(editorFile)}
          onOpenChange={(open) => {
            if (!open && editorFile?.dirty && !window.confirm('文件有未保存修改，确定放弃？')) return;
            if (!open) setEditorFile(null);
          }}
          title={editorFile ? `编辑远程文件 · ${editorFile.path}` : '编辑文件'}
          className={editorFile?.fullscreen ? 'max-w-[96vw]' : 'max-w-4xl'}
        >
          {editorFile && (
            <div className="space-y-3">
              <CodeFileEditor
                filename={editorFile.path}
                value={editorFile.content}
                onChange={(next) =>
                  setEditorFile((prev) => (prev ? { ...prev, content: next, dirty: true } : prev))
                }
                onSave={() => void handleSaveFile()}
                className={editorFile.fullscreen ? 'h-[76vh]' : 'h-[58vh]'}
              />
              <div className="flex items-center justify-between text-xs text-muted-foreground">
                <div className="flex items-center gap-3 font-mono text-[11px]">
                  <span>{editorFile.dirty ? '● 有未保存修改' : '已同步'}</span>
                  <span>{editorFile.content.split('\n').length} 行</span>
                  <span>{formatBytes(new Blob([editorFile.content]).size)}</span>
                </div>
                <div className="flex items-center gap-2">
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    className="h-8 text-xs"
                    onClick={() =>
                      setEditorFile((prev) =>
                        prev ? { ...prev, fullscreen: !prev.fullscreen } : prev,
                      )
                    }
                  >
                    {editorFile.fullscreen ? (
                      <Minimize2 className="h-3.5 w-3.5" />
                    ) : (
                      <Maximize2 className="h-3.5 w-3.5" />
                    )}
                    {editorFile.fullscreen ? '还原' : '全屏'}
                  </Button>
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-8 text-xs"
                    onClick={() => {
                      if (editorFile.dirty && !window.confirm('文件有未保存修改，确定放弃？')) return;
                      setEditorFile(null);
                    }}
                  >
                    关闭
                  </Button>
                  <Button
                    type="button"
                    size="sm"
                    className="h-8 text-xs"
                    disabled={editorFile.saving}
                    onClick={() => void handleSaveFile()}
                  >
                    {editorFile.saving ? (
                      <Loader2 className="h-3.5 w-3.5 animate-spin" />
                    ) : (
                      <Save className="h-3.5 w-3.5" />
                    )}
                    保存回远端
                  </Button>
                </div>
              </div>
            </div>
          )}
        </Dialog>

        {/* New File Dialog */}
        <Dialog open={newFileOpen} onOpenChange={setNewFileOpen} title="新建远程文件" className="max-w-sm">
          <form onSubmit={handleCreateFile} className="space-y-3">
            <div className="space-y-1.5">
              <Label className="text-xs">文件名（当前目录：{sftpListing?.cwd || '/'}）</Label>
              <Input
                autoFocus
                value={newFileName}
                onChange={(e) => setNewFileName(e.target.value)}
                placeholder="app.env 或 /tmp/test.sh"
                className="h-8 font-mono text-xs"
                required
              />
            </div>
            <div className="flex justify-end gap-2">
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-8 text-xs"
                onClick={() => setNewFileOpen(false)}
              >
                取消
              </Button>
              <Button type="submit" size="sm" className="h-8 text-xs">
                创建并编辑
              </Button>
            </div>
          </form>
        </Dialog>

        {/* Mkdir Dialog */}
        <Dialog open={mkdirOpen} onOpenChange={setMkdirOpen} title="新建远程目录" className="max-w-sm">
          <form onSubmit={handleMkdir} className="space-y-3">
            <div className="space-y-1.5">
              <Label className="text-xs">目录名（或绝对路径）</Label>
              <Input
                autoFocus
                value={mkdirName}
                onChange={(e) => setMkdirName(e.target.value)}
                placeholder="new-folder"
                className="h-8 font-mono text-xs"
                required
              />
            </div>
            <div className="flex justify-end gap-2">
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-8 text-xs"
                onClick={() => setMkdirOpen(false)}
              >
                取消
              </Button>
              <Button type="submit" size="sm" className="h-8 text-xs">
                创建
              </Button>
            </div>
          </form>
        </Dialog>

        {/* Rename Dialog */}
        <Dialog
          open={Boolean(renameTarget)}
          onOpenChange={(open) => !open && setRenameTarget(null)}
          title="重命名"
          className="max-w-sm"
        >
          <form onSubmit={handleRename} className="space-y-3">
            <div className="space-y-1.5">
              <Label className="text-xs">新名称（或新绝对路径）</Label>
              <Input
                autoFocus
                value={renameName}
                onChange={(e) => setRenameName(e.target.value)}
                className="h-8 font-mono text-xs"
                required
              />
            </div>
            <div className="flex justify-end gap-2">
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-8 text-xs"
                onClick={() => setRenameTarget(null)}
              >
                取消
              </Button>
              <Button type="submit" size="sm" className="h-8 text-xs">
                确定
              </Button>
            </div>
          </form>
        </Dialog>

        {/* Visual Chmod Matrix Dialog */}
        <Dialog
          open={Boolean(chmodTarget)}
          onOpenChange={(open) => !open && setChmodTarget(null)}
          title={`修改权限 (chmod) · ${chmodTarget?.name || ''}`}
          description={chmodTarget?.path}
          className="max-w-sm"
        >
          <form onSubmit={handleChmod} className="space-y-3 text-xs">
            <div className="space-y-1">
              <Label className="text-xs">八进制权限码</Label>
              <Input
                autoFocus
                value={chmodMode}
                onChange={(e) => setChmodMode(e.target.value.replace(/[^0-7]/g, '').slice(0, 4))}
                placeholder="755"
                className="h-8 font-mono text-xs"
                required
              />
            </div>
            <div className="grid grid-cols-3 gap-2 rounded-lg border bg-muted/20 p-2.5">
              {['所有者 (U)', '所属组 (G)', '其他 (O)'].map((label, roleIdx) => {
                const clean = chmodMode.slice(-3).padStart(3, '0');
                const val = Number.parseInt(clean[roleIdx] || '0', 8) || 0;
                const toggleBit = (bit: number) => {
                  const digits = clean.split('').map((d) => Number.parseInt(d, 8) || 0);
                  digits[roleIdx] ^= bit;
                  setChmodMode(digits.map((d) => d.toString(8)).join(''));
                };
                return (
                  <div key={label} className="space-y-1.5">
                    <div className="text-[10.5px] font-medium text-muted-foreground">{label}</div>
                    {[
                      { name: '读 r', bit: 4 },
                      { name: '写 w', bit: 2 },
                      { name: '执行 x', bit: 1 },
                    ].map((perm) => (
                      <label key={perm.name} className="flex cursor-pointer items-center gap-1.5">
                        <SftpCheckbox
                          checked={Boolean(val & perm.bit)}
                          onChange={() => toggleBit(perm.bit)}
                          ariaLabel={`${label} ${perm.name}`}
                        />
                        <span>{perm.name}</span>
                      </label>
                    ))}
                  </div>
                );
              })}
            </div>
            <div className="flex justify-end gap-2">
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="h-8 text-xs"
                onClick={() => setChmodTarget(null)}
              >
                取消
              </Button>
              <Button type="submit" size="sm" className="h-8 text-xs">
                应用权限
              </Button>
            </div>
          </form>
        </Dialog>
      </>
    );
  },
);
