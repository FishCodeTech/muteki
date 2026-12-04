import { desktopChatBridge } from "./desktopChatBridge";

const visibleThreadCounts = new Map<string, number>();

function syncVisibleThreads() {
  void desktopChatBridge()?.setVisibleThreads?.([...visibleThreadCounts.keys()]);
}

export function reportVisibleThread(threadId: string): () => void {
  const id = String(threadId || "").trim();
  if (!id) return () => {};
  const before = visibleThreadCounts.get(id) || 0;
  visibleThreadCounts.set(id, before + 1);
  if (!before) syncVisibleThreads();
  let released = false;
  return () => {
    if (released) return;
    released = true;
    const remaining = (visibleThreadCounts.get(id) || 1) - 1;
    if (remaining > 0) {
      visibleThreadCounts.set(id, remaining);
      return;
    }
    visibleThreadCounts.delete(id);
    syncVisibleThreads();
  };
}

export function isThreadVisibleInShell(threadId: string): boolean {
  return visibleThreadCounts.has(String(threadId || "").trim());
}
