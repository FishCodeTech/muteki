import {
  desktopChatBridge,
  type DesktopChatBridge,
  type DesktopSharePayload,
  type DesktopSharedAttachment,
} from "./desktopChatBridge";

type ShareConsumer = (payload: DesktopSharePayload) => void;

const MAX_SEEN_IDS = 128;
const seenIds = new Set<string>();
const pendingQueue: DesktopSharePayload[] = [];
let activeConsumer: ShareConsumer | null = null;
let onQueuedHook: (() => void) | null = null;

function rememberShareId(id: string): boolean {
  if (!id || seenIds.has(id)) return false;
  seenIds.add(id);
  if (seenIds.size > MAX_SEEN_IDS) {
    const oldest = seenIds.values().next().value;
    if (oldest) seenIds.delete(oldest);
  }
  return true;
}

export function normalizeSharePayload(raw: unknown): DesktopSharePayload | null {
  if (!raw || typeof raw !== "object") return null;
  const record = raw as Record<string, unknown>;
  const text = typeof record.text === "string" ? record.text : undefined;
  const rawAttachments = Array.isArray(record.attachments) ? record.attachments : [];
  const attachments: DesktopSharedAttachment[] = rawAttachments
    .filter((item): item is Record<string, unknown> => Boolean(item && typeof item === "object"))
    .map((item) => ({
      id: typeof item.id === "string" ? item.id : undefined,
      cacheId: typeof item.cacheId === "string" ? item.cacheId : undefined,
      draftId: typeof item.draftId === "string" ? item.draftId : undefined,
      name: typeof item.name === "string" && item.name.trim() ? item.name : "shared-file",
      type: typeof item.type === "string" ? item.type : "application/octet-stream",
      size: typeof item.size === "number" && Number.isFinite(item.size) ? item.size : 0,
      lastModified: typeof item.lastModified === "number" && Number.isFinite(item.lastModified) ? item.lastModified : undefined,
    }));
  const hasText = Boolean(text && text.trim().length > 0);
  if (!hasText && attachments.length === 0) return null;
  const id = typeof record.id === "string" && record.id.trim()
    ? record.id.trim()
    : `share:${record.receivedAt ?? Date.now()}:${attachments.length}:${hasText ? text!.length : 0}`;
  return {
    id,
    ...(hasText ? { text } : {}),
    ...(attachments.length > 0 ? { attachments } : {}),
    ...(typeof record.receivedAt === "number" ? { receivedAt: record.receivedAt } : {}),
  };
}

export function enqueueSharePayload(raw: unknown): boolean {
  const payload = normalizeSharePayload(raw);
  if (!payload || !rememberShareId(payload.id)) return false;
  if (activeConsumer) {
    activeConsumer(payload);
    return true;
  }
  pendingQueue.push(payload);
  onQueuedHook?.();
  return true;
}

export function registerShareConsumer(consumer: ShareConsumer): () => void {
  activeConsumer = consumer;
  if (pendingQueue.length > 0) {
    const queued = pendingQueue.splice(0, pendingQueue.length);
    for (const payload of queued) {
      consumer(payload);
    }
  }
  return () => {
    if (activeConsumer === consumer) activeConsumer = null;
  };
}

export async function pullPendingNativeShare(bridge: DesktopChatBridge | undefined = desktopChatBridge()): Promise<boolean> {
  if (!bridge?.consumePendingShare) return false;
  try {
    const payload = await bridge.consumePendingShare();
    return enqueueSharePayload(payload);
  } catch (error) {
    console.error("muteki.share.consume_failed", error);
    return false;
  }
}

export function subscribeNativeShare(onQueuedWithoutConsumer?: () => void): () => void {
  const bridge = desktopChatBridge();
  if (!bridge) return () => {};
  const previousHook = onQueuedHook;
  onQueuedHook = onQueuedWithoutConsumer || null;
  const off = bridge.onSharePayload?.((payload) => {
    enqueueSharePayload(payload);
  });
  void pullPendingNativeShare(bridge);
  return () => {
    off?.();
    if (onQueuedHook === (onQueuedWithoutConsumer || null)) {
      onQueuedHook = previousHook;
    }
  };
}

export async function restoreSharedAttachments(
  attachments: DesktopSharedAttachment[],
  bridge: DesktopChatBridge | undefined = desktopChatBridge(),
): Promise<{ files: File[]; errors: string[] }> {
  const files: File[] = [];
  const errors: string[] = [];
  if (!attachments.length) return { files, errors };
  if (!bridge?.restoreAttachment) {
    return {
      files,
      errors: attachments.map((att) => `${att.name}: 客户端未提供附件恢复接口`),
    };
  }
  for (const att of attachments) {
    const cacheId = att.cacheId || att.id || "";
    const draftId = att.draftId || "share";
    if (!cacheId) {
      errors.push(`${att.name}: 缺少分享附件缓存标识`);
      continue;
    }
    try {
      const restored = await bridge.restoreAttachment({ id: cacheId, draftId });
      if (!restored || !(restored.data instanceof ArrayBuffer)) {
        errors.push(`${att.name}: 分享附件内容无效`);
        continue;
      }
      files.push(
        new File([restored.data], restored.name || att.name || "shared-file", {
          type: restored.type || att.type || "application/octet-stream",
          lastModified: restored.lastModified || att.lastModified || Date.now(),
        }),
      );
    } catch (cause) {
      errors.push(`${att.name}: ${cause instanceof Error ? cause.message : String(cause)}`);
    }
  }
  return { files, errors };
}

export function resetShareQueueForTests(): void {
  seenIds.clear();
  pendingQueue.length = 0;
  activeConsumer = null;
  onQueuedHook = null;
}
