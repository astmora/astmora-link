import {
  Boxes,
  Cloud,
  Cpu,
  Database,
  Globe,
  Laptop,
  Search,
  Server,
  Smartphone,
  Tablet,
  Terminal,
} from 'lucide-react';
import { cn } from '../lib/utils';

export type NormalizedPlatform =
  | 'windows'
  | 'linux'
  | 'macos'
  | 'android'
  | 'harmonyos'
  | 'unknown';

export function normalizePlatform(
  platform?: string | null,
  kind?: string | null,
): NormalizedPlatform {
  const p = (platform || '').trim().toLowerCase();
  if (p === 'windows' || p === 'win32' || p === 'win') return 'windows';
  if (p === 'linux') return 'linux';
  if (p === 'macos' || p === 'darwin' || p === 'osx') return 'macos';
  if (p === 'android') return 'android';
  if (p === 'harmonyos' || p === 'ohos' || p === 'harmony') return 'harmonyos';
  const k = (kind || '').trim().toLowerCase();
  if (k === 'phone' || k === 'tablet') return 'android';
  return 'unknown';
}

/** Crisp 4-pane Windows 11 grid emblem (24x24). */
export function WindowsLogo({ className = 'h-4 w-4' }: { className?: string }) {
  return (
    <svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true" className={className}>
      <rect x="2.5" y="2.5" width="8.75" height="8.75" rx="1.4" />
      <rect x="12.75" y="2.5" width="8.75" height="8.75" rx="1.4" />
      <rect x="2.5" y="12.75" width="8.75" height="8.75" rx="1.4" />
      <rect x="12.75" y="12.75" width="8.75" height="8.75" rx="1.4" />
    </svg>
  );
}

/** Clean high-contrast Linux Tux penguin silhouette (24x24, evenodd cutouts for eyes, beak, belly). */
export function LinuxLogo({ className = 'h-4 w-4' }: { className?: string }) {
  return (
    <svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true" className={className}>
      <path
        fillRule="evenodd"
        clipRule="evenodd"
        d="M12 2.1C9.4 2.1 7.7 4.05 7.7 6.85c0 1.05.24 1.98.66 2.75C6.42 11.08 4.95 13.45 4.95 16.1c0 1.5.56 2.68 1.6 3.36-.64.31-1.02.8-1.02 1.34 0 .88.96 1.4 2.52 1.4 1.34 0 2.38-.39 2.98-1.03.3.05.62.08.97.08.35 0 .67-.03.97-.08.6.64 1.64 1.03 2.98 1.03 1.56 0 2.52-.52 2.52-1.4 0-.54-.38-1.03-1.02-1.34 1.04-.68 1.6-1.86 1.6-3.36 0-2.65-1.47-5.02-3.41-6.5.42-.77.66-1.7.66-2.75C16.3 4.05 14.6 2.1 12 2.1Zm-1.7 3.65a.85.85 0 1 1 0 1.7.85.85 0 0 1 0-1.7Zm3.4 0a.85.85 0 1 1 0 1.7.85.85 0 0 1 0-1.7ZM10.15 8.55c.58-.36 1.2-.55 1.85-.55s1.27.19 1.85.55c.26.16.24.54-.03.68l-1.54.78a.62.62 0 0 1-.56 0l-1.54-.78c-.27-.14-.29-.52-.03-.68ZM12 11.05c2.28 0 3.78 2.02 3.78 4.55 0 2.22-1.46 3.55-3.78 3.55s-3.78-1.33-3.78-3.55c0-2.53 1.5-4.55 3.78-4.55Z"
      />
    </svg>
  );
}

/** Clean Apple silhouette for macOS nodes (24x24). */
export function AppleLogo({ className = 'h-4 w-4' }: { className?: string }) {
  return (
    <svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true" className={className}>
      <path d="M15.66 2.25c.08 1.15-.33 2.26-1.02 3.05-.68.79-1.82 1.4-2.93 1.31-.12-1.1.38-2.25 1.03-2.98.72-.82 1.94-1.41 2.92-1.38Zm3.65 14.48c-.44 1.02-.65 1.48-1.22 2.38-.79 1.24-1.91 2.79-3.29 2.8-1.23.01-1.55-.8-3.22-.79-1.67.01-2.02.81-3.25.8-1.38-.01-2.44-1.41-3.23-2.65-2.22-3.48-2.46-7.57-1.09-9.73.98-1.54 2.53-2.44 3.98-2.44 1.48 0 2.41.81 3.63.81 1.19 0 1.91-.81 3.62-.81 1.3 0 2.68.71 3.65 1.93-3.21 1.76-2.69 6.35.42 7.7Z" />
    </svg>
  );
}

/** Iconic Android robot head silhouette with antennae & eyes (24x24). */
export function AndroidLogo({ className = 'h-4 w-4' }: { className?: string }) {
  return (
    <svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true" className={className}>
      <path
        fillRule="evenodd"
        clipRule="evenodd"
        d="M16.17 8.42 17.7 5.78a.65.65 0 0 0-1.12-.65l-1.58 2.74a9.2 9.2 0 0 0-6 0L7.42 5.13a.65.65 0 1 0-1.12.65l1.53 2.64C5.28 9.85 3.6 12.46 3.5 15.55V17a1.5 1.5 0 0 0 1.5 1.5h14a1.5 1.5 0 0 0 1.5-1.5v-1.45c-.1-3.09-1.78-5.7-4.33-7.13ZM8.75 13.75a1.1 1.1 0 1 1 0-2.2 1.1 1.1 0 0 1 0 2.2Zm6.5 0a1.1 1.1 0 1 1 0-2.2 1.1 1.1 0 0 1 0 2.2Z"
      />
    </svg>
  );
}

/** Minimal HarmonyOS ring + underline emblem (24x24). */
export function HarmonyLogo({ className = 'h-4 w-4' }: { className?: string }) {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" aria-hidden="true" className={className}>
      <circle cx="12" cy="10.5" r="5.5" strokeWidth="2.4" />
      <path d="M7.5 19.5h9" strokeWidth="2.4" strokeLinecap="round" />
    </svg>
  );
}

export interface PlatformVisualMeta {
  platform: NormalizedPlatform;
  label: string;
  shortLabel: string;
  /** Icon foreground color for bare icons */
  iconClass: string;
  /** Avatar container background + foreground + subtle ring */
  avatarClass: string;
  /** Inline pill badge classes */
  badgeClass: string;
  /** Hex / RGBA colors for SVG topology nodes */
  svgFill: string;
  svgTextClass: string;
}

export function getPlatformMeta(
  platform?: string | null,
  kind?: string | null,
  isPrimaryNode = true,
): PlatformVisualMeta {
  const k = (kind || '').trim().toLowerCase();
  if (!isPrimaryNode) {
    if (k === 'mysql' || k === 'postgres' || k === 'sqlite') {
      return {
        platform: 'unknown',
        label: k === 'postgres' ? 'PostgreSQL' : k === 'sqlite' ? 'SQLite' : 'MySQL',
        shortLabel: k === 'postgres' ? 'PG' : k === 'sqlite' ? 'SQLite' : 'MySQL',
        iconClass: 'text-cyan-600 dark:text-cyan-400',
        avatarClass: 'bg-cyan-500/14 text-cyan-600 dark:text-cyan-400 ring-1 ring-cyan-500/20',
        badgeClass: 'border-cyan-500/30 bg-cyan-500/10 text-cyan-700 dark:text-cyan-300',
        svgFill: 'rgba(6,182,212,0.16)',
        svgTextClass: 'text-cyan-500',
      };
    }
    if (k === 'docker') {
      return {
        platform: 'unknown',
        label: 'Docker',
        shortLabel: 'Docker',
        iconClass: 'text-blue-600 dark:text-blue-400',
        avatarClass: 'bg-blue-500/14 text-blue-600 dark:text-blue-400 ring-1 ring-blue-500/20',
        badgeClass: 'border-blue-500/30 bg-blue-500/10 text-blue-700 dark:text-blue-300',
        svgFill: 'rgba(59,130,246,0.16)',
        svgTextClass: 'text-blue-500',
      };
    }
    if (k === 'redis') {
      return {
        platform: 'unknown',
        label: 'Redis',
        shortLabel: 'Redis',
        iconClass: 'text-rose-600 dark:text-rose-400',
        avatarClass: 'bg-rose-500/14 text-rose-600 dark:text-rose-400 ring-1 ring-rose-500/20',
        badgeClass: 'border-rose-500/30 bg-rose-500/10 text-rose-700 dark:text-rose-300',
        svgFill: 'rgba(244,63,94,0.16)',
        svgTextClass: 'text-rose-500',
      };
    }
    if (k === 's3') {
      return {
        platform: 'unknown',
        label: 'S3 对象存储',
        shortLabel: 'S3',
        iconClass: 'text-indigo-600 dark:text-indigo-400',
        avatarClass: 'bg-indigo-500/14 text-indigo-600 dark:text-indigo-400 ring-1 ring-indigo-500/20',
        badgeClass: 'border-indigo-500/30 bg-indigo-500/10 text-indigo-700 dark:text-indigo-300',
        svgFill: 'rgba(99,102,241,0.16)',
        svgTextClass: 'text-indigo-500',
      };
    }
    if (k === 'elasticsearch') {
      return {
        platform: 'unknown',
        label: 'Elasticsearch',
        shortLabel: 'ES',
        iconClass: 'text-teal-600 dark:text-teal-400',
        avatarClass: 'bg-teal-500/14 text-teal-600 dark:text-teal-400 ring-1 ring-teal-500/20',
        badgeClass: 'border-teal-500/30 bg-teal-500/10 text-teal-700 dark:text-teal-300',
        svgFill: 'rgba(20,184,166,0.16)',
        svgTextClass: 'text-teal-500',
      };
    }
    return {
      platform: 'unknown',
      label: k ? k.toUpperCase() : 'SERVICE',
      shortLabel: k ? k.toUpperCase() : 'SVC',
      iconClass: 'text-amber-600 dark:text-amber-400',
      avatarClass: 'bg-amber-500/14 text-amber-600 dark:text-amber-400 ring-1 ring-amber-500/20',
      badgeClass: 'border-amber-500/30 bg-amber-500/10 text-amber-700 dark:text-amber-300',
      svgFill: 'rgba(245,158,11,0.16)',
      svgTextClass: 'text-amber-500',
    };
  }

  const p = normalizePlatform(platform, kind);
  switch (p) {
    case 'windows':
      return {
        platform: 'windows',
        label: 'Windows',
        shortLabel: 'Win',
        iconClass: 'text-sky-600 dark:text-sky-400',
        avatarClass: 'bg-sky-500/14 text-sky-600 dark:text-sky-400 ring-1 ring-sky-500/25',
        badgeClass: 'border-sky-500/30 bg-sky-500/10 text-sky-700 dark:text-sky-300',
        svgFill: 'rgba(14,165,233,0.16)',
        svgTextClass: 'text-sky-500',
      };
    case 'linux':
      if (k === 'server') {
        return {
          platform: 'linux',
          label: 'Linux 服务器',
          shortLabel: 'Linux',
          iconClass: 'text-amber-600 dark:text-amber-400',
          avatarClass: 'bg-amber-500/15 text-amber-600 dark:text-amber-400 ring-1 ring-amber-500/25',
          badgeClass: 'border-amber-500/30 bg-amber-500/10 text-amber-700 dark:text-amber-300',
          svgFill: 'rgba(245,158,11,0.17)',
          svgTextClass: 'text-amber-500',
        };
      }
      return {
        platform: 'linux',
        label: 'Linux 桌面',
        shortLabel: 'Linux',
        iconClass: 'text-orange-600 dark:text-orange-400',
        avatarClass: 'bg-orange-500/15 text-orange-600 dark:text-orange-400 ring-1 ring-orange-500/25',
        badgeClass: 'border-orange-500/30 bg-orange-500/10 text-orange-700 dark:text-orange-300',
        svgFill: 'rgba(249,115,22,0.17)',
        svgTextClass: 'text-orange-500',
      };
    case 'macos':
      return {
        platform: 'macos',
        label: 'macOS',
        shortLabel: 'macOS',
        iconClass: 'text-zinc-700 dark:text-zinc-200',
        avatarClass: 'bg-zinc-500/14 text-zinc-700 dark:text-zinc-200 ring-1 ring-zinc-500/25',
        badgeClass: 'border-zinc-500/30 bg-zinc-500/10 text-zinc-700 dark:text-zinc-300',
        svgFill: 'rgba(113,113,122,0.18)',
        svgTextClass: 'text-zinc-500 dark:text-zinc-300',
      };
    case 'android':
      return {
        platform: 'android',
        label: k === 'tablet' ? 'Android 平板' : 'Android',
        shortLabel: k === 'tablet' ? '平板' : 'Android',
        iconClass: 'text-emerald-600 dark:text-emerald-400',
        avatarClass: 'bg-emerald-500/14 text-emerald-600 dark:text-emerald-400 ring-1 ring-emerald-500/25',
        badgeClass: 'border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300',
        svgFill: 'rgba(16,185,129,0.16)',
        svgTextClass: 'text-emerald-500',
      };
    case 'harmonyos':
      return {
        platform: 'harmonyos',
        label: k === 'tablet' ? 'HarmonyOS 平板' : 'HarmonyOS',
        shortLabel: k === 'tablet' ? '鸿蒙平板' : 'Harmony',
        iconClass: 'text-violet-600 dark:text-violet-400',
        avatarClass: 'bg-violet-500/14 text-violet-600 dark:text-violet-400 ring-1 ring-violet-500/25',
        badgeClass: 'border-violet-500/30 bg-violet-500/10 text-violet-700 dark:text-violet-300',
        svgFill: 'rgba(139,92,246,0.16)',
        svgTextClass: 'text-violet-500',
      };
    default:
      return {
        platform: 'unknown',
        label: k === 'desktop' ? '电脑' : k === 'server' ? '服务器' : k.toUpperCase() || '节点',
        shortLabel: k === 'desktop' ? 'PC' : 'Node',
        iconClass: 'text-muted-foreground',
        avatarClass: 'bg-muted text-muted-foreground ring-1 ring-border/70',
        badgeClass: 'border-border/70 bg-muted text-muted-foreground',
        svgFill: 'rgba(148,163,184,0.16)',
        svgTextClass: 'text-slate-400',
      };
  }
}

/**
 * Unified OS-aware asset icon: distinguishes Windows (sky 4-pane), Linux (orange/amber Tux),
 * macOS (Apple), Android (emerald bugdroid), HarmonyOS (violet ring), and service assets.
 */
export function AssetPlatformIcon({
  platform,
  kind,
  isPrimaryNode = true,
  className = 'h-4 w-4 shrink-0',
  colored = true,
}: {
  platform?: string | null;
  kind?: string | null;
  isPrimaryNode?: boolean;
  className?: string;
  colored?: boolean;
}) {
  const k = (kind || '').trim().toLowerCase();
  const meta = getPlatformMeta(platform, kind, isPrimaryNode);
  const cls = cn('shrink-0', colored ? meta.iconClass : '', className);

  if (isPrimaryNode) {
    switch (meta.platform) {
      case 'windows':
        return <WindowsLogo className={cls} />;
      case 'linux':
        return <LinuxLogo className={cls} />;
      case 'macos':
        return <AppleLogo className={cls} />;
      case 'android':
        return <AndroidLogo className={cls} />;
      case 'harmonyos':
        return <HarmonyLogo className={cls} />;
      default:
        break;
    }
  }

  switch (k) {
    case 'phone':
      return <Smartphone className={cls} />;
    case 'tablet':
      return <Tablet className={cls} />;
    case 'desktop':
      return <Laptop className={cls} />;
    case 'redis':
    case 'docker':
      return <Boxes className={cls} />;
    case 'mysql':
    case 'postgres':
    case 'sqlite':
      return <Database className={cls} />;
    case 's3':
      return <Cloud className={cls} />;
    case 'elasticsearch':
      return <Search className={cls} />;
    case 'iot':
      return <Cpu className={cls} />;
    case 'http':
    case 'web':
      return <Globe className={cls} />;
    case 'ssh':
    case 'tcp':
      return <Terminal className={cls} />;
    default:
      return <Server className={cls} />;
  }
}

/** Color-coded OS / Asset pill badge (`Windows`, `Linux 桌面`, `Linux 服务器`, `Android`, etc.). */
export function PlatformBadge({
  platform,
  kind,
  isPrimaryNode = true,
  compact = false,
  className,
}: {
  platform?: string | null;
  kind?: string | null;
  isPrimaryNode?: boolean;
  compact?: boolean;
  className?: string;
}) {
  const meta = getPlatformMeta(platform, kind, isPrimaryNode);
  return (
    <span
      className={cn(
        'inline-flex shrink-0 items-center gap-1 rounded border px-1.5 py-0.5 text-[10px] font-medium leading-none',
        meta.badgeClass,
        className,
      )}
    >
      <AssetPlatformIcon
        platform={platform}
        kind={kind}
        isPrimaryNode={isPrimaryNode}
        className="h-2.5 w-2.5"
        colored={false}
      />
      <span>{compact ? meta.shortLabel : meta.label}</span>
    </span>
  );
}
