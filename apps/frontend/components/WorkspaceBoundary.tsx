"use client";

import { Component, useEffect, useRef, useState, type ErrorInfo, type ReactNode } from "react";
import { ActionSwapLabel, Button } from "@muteki/ui";

export function errorLogFields(error: unknown, info?: ErrorInfo) {
  if (error instanceof Error) {
    return {
      name: error.name || "Error",
      message: error.message || String(error),
      stack: error.stack || "",
      componentStack: info?.componentStack || "",
    };
  }
  const row = error && typeof error === "object" ? (error as Record<string, unknown>) : null;
  return {
    name: typeof row?.name === "string" && row.name ? row.name : "Error",
    message: typeof row?.message === "string" ? row.message : String(error ?? "Unknown error"),
    stack: typeof row?.stack === "string" ? row.stack : "",
    componentStack: info?.componentStack || "",
  };
}

export function formatErrorSummary(error: unknown): string {
  const { name, message } = errorLogFields(error);
  return message ? `${name}: ${message}` : name;
}

export function formatErrorDetail(error: unknown, componentStack?: string): string {
  const fields = errorLogFields(error, componentStack ? { componentStack } : undefined);
  const summary = formatErrorSummary(error);
  const parts = [summary];
  if (fields.stack && fields.stack !== summary) {
    parts.push(fields.stack.startsWith(summary) ? fields.stack.slice(summary.length).trimStart() : fields.stack);
  }
  if (fields.componentStack.trim()) {
    parts.push(`Component stack:\n${fields.componentStack.trim()}`);
  }
  return parts.filter(Boolean).join("\n\n");
}

export function CopyErrorDetailButton({ detail }: { detail: string }) {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<number | null>(null);

  useEffect(() => () => {
    if (timerRef.current !== null) window.clearTimeout(timerRef.current);
  }, []);

  if (!detail) return null;

  const copy = () => {
    void navigator.clipboard?.writeText(detail).then(() => {
      setCopied(true);
      if (timerRef.current !== null) window.clearTimeout(timerRef.current);
      timerRef.current = window.setTimeout(() => {
        timerRef.current = null;
        setCopied(false);
      }, 1600);
    }).catch(() => {});
  };

  return (
    <Button variant="ghost" onClick={copy}>
      <ActionSwapLabel active={copied} idle="复制错误详情" activeLabel="已复制" />
    </Button>
  );
}

export function WorkspaceErrorDetails({ summary, detail }: { summary: string; detail: string }) {
  if (!summary && !detail) return null;
  return (
    <details className="workspace-route-error-details" data-testid="workspace-error-details">
      <summary>{summary || "查看错误详情"}</summary>
      {detail ? <pre className="workspace-route-error-stack">{detail}</pre> : null}
    </details>
  );
}

type Props = { name: string; resetKey: string; onRetry?: () => void; children: ReactNode };
type State = { failed: boolean; resetKey: string; errorSummary: string; errorDetail: string };

export class WorkspaceBoundary extends Component<Props, State> {
  state: State = { failed: false, resetKey: this.props.resetKey, errorSummary: "", errorDetail: "" };

  static getDerivedStateFromError(error: Error): Partial<State> {
    return {
      failed: true,
      errorSummary: formatErrorSummary(error),
      errorDetail: formatErrorDetail(error),
    };
  }

  static getDerivedStateFromProps(props: Props, state: State): Partial<State> | null {
    return props.resetKey !== state.resetKey
      ? { failed: false, resetKey: props.resetKey, errorSummary: "", errorDetail: "" }
      : null;
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    const fields = errorLogFields(error, info);
    console.error("muteki.workspace.render_failed", {
      workspace: this.props.name,
      name: fields.name,
      message: fields.message,
      stack: fields.stack,
      componentStack: fields.componentStack,
    });
    this.setState({
      errorSummary: formatErrorSummary(error),
      errorDetail: formatErrorDetail(error, fields.componentStack),
    });
  }

  private retry = () => {
    this.props.onRetry?.();
    this.setState({ failed: false, errorSummary: "", errorDetail: "" });
  };

  render() {
    if (!this.state.failed) return this.props.children;
    return (
      <div className="workspace-route-state" data-workspace-error={this.props.name}>
        <section className="workspace-route-card" aria-label={`${this.props.name}加载失败`}>
          <h1>{this.props.name}暂时无法显示</h1>
          <p role="alert">工作区加载失败。可以重新尝试，或通过侧栏打开其他工作区。</p>
          <WorkspaceErrorDetails summary={this.state.errorSummary} detail={this.state.errorDetail} />
          <div className="workspace-route-actions">
            <Button variant="primary" onClick={this.retry}>重新尝试</Button>
            <CopyErrorDetailButton detail={this.state.errorDetail} />
          </div>
        </section>
      </div>
    );
  }
}
