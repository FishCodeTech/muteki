"use client";

import Link from "@/lib/navigation";
import { Button } from "@muteki/ui";
import {
  CopyErrorDetailButton,
  WorkspaceErrorDetails,
  formatErrorDetail,
  formatErrorSummary,
} from "@/components/WorkspaceBoundary";

export default function WorkspaceError({
  error,
  componentStack,
  reset,
}: {
  error: Error & { digest?: string };
  componentStack?: string;
  reset: () => void;
}) {
  const summary = formatErrorSummary(error);
  const detail = formatErrorDetail(error, componentStack);
  return (
    <main className="workspace-route-state">
      <section className="workspace-route-card" aria-labelledby="workspace-error-title">
        <h1 id="workspace-error-title">工作区暂时无法显示</h1>
        <p role="alert">页面加载出现问题。可以重新尝试，或返回首页选择其他工作区。</p>
        <WorkspaceErrorDetails summary={summary} detail={detail} />
        <div className="workspace-route-actions">
          <Button variant="primary" onClick={reset}>重新尝试</Button>
          <CopyErrorDetailButton detail={detail} />
          <Link href="/">返回首页</Link>
        </div>
      </section>
    </main>
  );
}
