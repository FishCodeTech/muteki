"use client";

import { useParams, useSearchParams } from "@/lib/navigation";
import { useLayoutEffect } from "react";
import { RunSideChatWindow } from "@/components/run-side/RunSideChat";

export default function Page() {
  const params = useParams<{ id?: string | string[]; thread?: string | string[] }>();
  const searchParams = useSearchParams();
  const first = (value?: string | string[]) => decodeURIComponent((Array.isArray(value) ? value[0] : value) || "");
  const runId = first(params?.id);
  const threadId = first(params?.thread);
  const detached = searchParams.get("popout") === "1";
  useLayoutEffect(() => {
    if (!detached) return;
    const root = document.documentElement;
    root.dataset.runSidePopout = "true";
    return () => { delete root.dataset.runSidePopout; };
  }, [detached]);
  if (!runId) return null;
  return <RunSideChatWindow key={runId} runId={runId} threadId={threadId} detached={detached} />;
}
