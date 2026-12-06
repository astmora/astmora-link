import React from 'react';
import { AlertTriangle, RefreshCw } from 'lucide-react';
import { Button } from './ui/button';

interface ErrorBoundaryProps {
  children: React.ReactNode;
  title?: string;
  compact?: boolean;
}

interface ErrorBoundaryState {
  error: Error | null;
}

export class ErrorBoundary extends React.Component<ErrorBoundaryProps, ErrorBoundaryState> {
  state: ErrorBoundaryState = { error: null };

  static getDerivedStateFromError(error: Error): ErrorBoundaryState {
    return { error };
  }

  componentDidCatch(error: Error, info: React.ErrorInfo): void {
    console.error('[MoraLink ErrorBoundary]', error, info.componentStack);
  }

  render() {
    if (!this.state.error) {
      return this.props.children;
    }
    const { title = '页面模块出现异常', compact = false } = this.props;
    return (
      <div
        className={
          compact
            ? 'flex h-full min-h-[220px] flex-col items-center justify-center gap-3 p-6 text-center'
            : 'flex min-h-screen flex-col items-center justify-center gap-3 bg-background p-6 text-center text-foreground'
        }
      >
        <div className="flex h-10 w-10 items-center justify-center rounded-full bg-destructive/15 text-destructive">
          <AlertTriangle className="h-5 w-5" />
        </div>
        <div className="space-y-1">
          <h2 className="text-sm font-semibold">{title}</h2>
          <p className="max-w-md break-all font-mono text-xs text-muted-foreground">
            {this.state.error.message || String(this.state.error)}
          </p>
        </div>
        <div className="flex items-center gap-2">
          <Button
            type="button"
            size="sm"
            variant="outline"
            onClick={() => this.setState({ error: null })}
          >
            <RefreshCw className="mr-1.5 h-3.5 w-3.5" />
            重试渲染
          </Button>
          {!compact && (
            <Button
              type="button"
              size="sm"
              onClick={() => window.location.reload()}
            >
              刷新页面
            </Button>
          )}
        </div>
      </div>
    );
  }
}
