import { browserControlHost } from "./browserControl";
import { apiFetch, apiRequestUrl } from "./serviceAuth";

export type ConversationStreamStatus =
  | "idle"
  | "connecting"
  | "connected"
  | "reconnecting"
  | "auth_required";

type Ticket =
  | { status: "ok"; ticket: string; workspace: boolean }
  | { status: "auth_required" }
  | { status: "empty" };

export async function mintConversationTicket(signal?: AbortSignal): Promise<Ticket> {
  try {
    const response = await apiFetch("/api/auth/ticket", { method: "POST", signal });
    if (response.status === 401 || response.status === 403) return { status: "auth_required" };
    if (!response.ok) return { status: "empty" };
    const data = await response.json();
    return data?.ticket
      ? { status: "ok", ticket: String(data.ticket), workspace: data.conversation_live === true }
      : { status: "empty" };
  } catch {
    return { status: "empty" };
  }
}

type Selection = {
  threadId: string;
  after: () => number;
  status: (status: ConversationStreamStatus) => void;
  frame: (kind: string, data: unknown) => void;
  legacy: () => void;
  error: (message: string) => void;
};

type Watch = {
  slot: string;
  selection: Selection | null;
  revision: number;
  request: AbortController | null;
};

let slotSeq = 0;

export class WorkspaceConversationStream {
  private users = 0;
  private lifetime: AbortController | null = null;
  private source: EventSource | null = null;
  private connection: string | null = null;
  private watches = new Map<string, Watch>();
  private revision = 0;
  private retry: ReturnType<typeof setTimeout> | null = null;
  private delay = 500;
  private connectionStatus: ConversationStreamStatus = "connecting";
  private legacy = false;

  start = () => {
    this.users += 1;
    if (this.users === 1) {
      const lifetime = new AbortController();
      this.lifetime = lifetime;
      this.legacy = false;
      this.delay = 500;
      this.connectionStatus = "connecting";
      void this.connect(lifetime);
    }
    let released = false;
    return () => {
      if (released) return;
      released = true;
      this.users = Math.max(0, this.users - 1);
      if (this.users > 0) return;
      this.lifetime?.abort();
      this.lifetime = null;
      this.closeSource();
      if (this.retry !== null) clearTimeout(this.retry);
      this.retry = null;
    };
  };

  get active(): boolean {
    return this.users > 0;
  }

  watch(selection: Selection) {
    slotSeq += 1;
    const entry: Watch = { slot: `s${slotSeq}`, selection, revision: 0, request: null };
    this.watches.set(entry.slot, entry);
    if (this.legacy) selection.legacy();
    else {
      selection.status(this.connection ? "connecting" : this.connectionStatus);
      void this.update(entry);
    }
    return () => {
      if (this.watches.get(entry.slot) !== entry) return;
      this.watches.delete(entry.slot);
      entry.selection = null;
      void this.update(entry);
    };
  }

  private closeSource() {
    for (const entry of this.watches.values()) {
      entry.request?.abort();
      entry.request = null;
    }
    this.source?.close();
    this.source = null;
    this.connection = null;
  }

  private setStatus(status: ConversationStreamStatus) {
    this.connectionStatus = status;
    for (const entry of this.watches.values()) entry.selection?.status(status);
  }

  private reconnect(lifetime: AbortController) {
    if (lifetime.signal.aborted || this.retry !== null) return;
    this.closeSource();
    this.setStatus("reconnecting");
    this.retry = setTimeout(() => {
      this.retry = null;
      void this.connect(lifetime);
    }, this.delay);
    this.delay = Math.min(this.delay * 2, 10_000);
  }

  private async connect(lifetime: AbortController) {
    const ticket = await mintConversationTicket(lifetime.signal);
    if (lifetime.signal.aborted) return;
    if (ticket.status === "auth_required") {
      this.setStatus("auth_required");
      return;
    }
    if (ticket.status === "empty") {
      this.reconnect(lifetime);
      return;
    }
    if (!ticket.workspace) {
      this.legacy = true;
      for (const entry of this.watches.values()) entry.selection?.legacy();
      return;
    }
    const query = new URLSearchParams({ ticket: ticket.ticket, browser_host: browserControlHost() });
    const source = new EventSource(apiRequestUrl(`/api/threads/live/events?${query}`));
    this.source = source;
    source.onerror = () => {
      if (this.source === source) this.reconnect(lifetime);
    };
    source.addEventListener("ready", (event) => {
      if (this.source !== source) return;
      this.connection = (event as MessageEvent<string>).data;
      this.delay = 500;
      this.connectionStatus = "connected";
      for (const entry of this.watches.values()) void this.update(entry);
    });
    source.addEventListener("thread", (event) => {
      if (this.source !== source) return;
      let frame: { slot?: unknown; revision?: unknown; kind?: unknown; data?: unknown };
      try {
        frame = JSON.parse((event as MessageEvent<string>).data);
      } catch {
        for (const entry of this.watches.values()) entry.selection?.error("对话事件无法解析");
        return;
      }
      const entry = this.watches.get(String(frame.slot ?? ""));
      const selection = entry?.selection;
      if (!entry || !selection || frame.revision !== entry.revision) return;
      if (frame.kind === "selected") selection.status("connected");
      selection.frame(String(frame.kind), frame.data);
    });
  }

  private async update(entry: Watch) {
    const revision = ++this.revision;
    entry.revision = revision;
    entry.request?.abort();
    entry.request = null;
    const connection = this.connection;
    const lifetime = this.lifetime;
    if (!connection || !lifetime || lifetime.signal.aborted) return;
    const selection = entry.selection;
    const request = new AbortController();
    entry.request = request;
    try {
      const response = await apiFetch("/api/threads/live/selection", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          connection,
          slot: entry.slot,
          revision,
          thread_id: selection?.threadId ?? null,
          after: selection?.after() ?? 0,
        }),
        signal: request.signal,
      });
      if (request.signal.aborted || response.ok || !selection) return;
      if (response.status === 401 || response.status === 403) {
        this.closeSource();
        this.setStatus("auth_required");
      } else if (response.status === 404) {
        selection.frame("deleted", null);
      } else if (response.status === 410 || response.status >= 500) {
        this.reconnect(lifetime);
      } else {
        selection.error(`切换对话实时订阅失败（HTTP ${response.status}）`);
      }
    } catch {
      if (!request.signal.aborted && selection) this.reconnect(lifetime);
    } finally {
      if (entry.request === request) entry.request = null;
    }
  }
}

const sharedStreams = new Map<string, WorkspaceConversationStream>();

export function sharedWorkspaceConversationStream(key: string): WorkspaceConversationStream {
  const existing = sharedStreams.get(key);
  if (existing) return existing;
  for (const [staleKey, stream] of sharedStreams) if (!stream.active) sharedStreams.delete(staleKey);
  const stream = new WorkspaceConversationStream();
  sharedStreams.set(key, stream);
  return stream;
}
