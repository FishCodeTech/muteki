export interface DesktopTerminalEvent {
  id: string;
  type: "open" | "message" | "close" | "error";
  data?: string;
  code?: number | string;
  message?: string;
}

export interface DesktopPreviewEvent {
  id: string; threadId: string; url: string; title?: string;
  status?: string; message?: string; canGoBack?: boolean; canGoForward?: boolean;
}

export interface DesktopReportPreviewPayload {
  revision: number;
  text: string;
  wide: boolean;
  theme: "light" | "dark";
  lang: string;
  motion: string;
  appearance: Array<[string, string]>;
  restoreScroll?: number;
}

export interface DesktopReportPreviewEvent {
  surfaceId: string;
  event: { type: "rendered"; revision: number }
    | { type: "scroll"; ratio: number }
    | { type: "link"; href: string; newWindow: boolean }
    | { type: "image"; src: string; name: string }
    | { type: "error" };
}

export interface DesktopReportPointer {
  phase: "start" | "move" | "finish" | "click";
  x: number;
  y: number;
  count?: number;
  extend?: boolean;
  newWindow?: boolean;
}

export type NativeCapabilityId = "pathSelection" | "workspaceFileActions" | "preview" | "attachmentCache" | "terminal" | "microphone" | "notifications" | "deepLinks";
export interface NativeCapability { supported: boolean; host: "desktop-client" | "service"; code?: string; reason?: string }
export interface NativeCapabilityManifest { version: 1; host: "desktop-client"; entries: Record<NativeCapabilityId, NativeCapability> }
export type DesktopChannelTransport = "pipe" | "quic" | "tls" | "tcp" | "ws" | "wss" | "unix";
export interface DesktopChannelStats {
  transport: string;
  txRawBytes: number;
  txWireBytes: number;
  rxRawBytes: number;
  rxWireBytes: number;
  activeStreams: number;
  lastRttMs: number | null;
}
export interface DesktopConnectionProfile {
  id: string;
  name: string;
  uri: string;
  lastConnectedAt?: number;
}
export interface DesktopNativeState { configuring?:boolean; status?:string; message?:string; platform?:string; connectionMode?:"local"|"external"; channelTransport?:DesktopChannelTransport; channelStats?:DesktopChannelStats; localAvailable?:boolean; profiles?:DesktopConnectionProfile[]; previewFocused?: boolean; dockBadge?: string | null; notificationOwner?: boolean; notificationWorkspaceKey?: string; notificationVisibleThreadIds?: string[]; route?: string; environment?: { id: string }; connectionVersion?: number; serviceId?: string; identityId?: string; origin?: string; transportOrigin?: string; desktopVersion?: string; serviceVersion?: string; remoteUiBuild?: string; remoteAppearanceContract?: string; capabilities?: unknown }
export interface DesktopDockBadgeThread { threadId: string; visibleThreadIds?: string[] }
export interface DesktopDockBadgeInput extends DesktopNotificationScope { threads: DesktopDockBadgeThread[] }
export interface DesktopDockBadgeResult extends DesktopNotificationScope { count: number; badge: string | null }
export interface DesktopSpeechInput extends DesktopNotificationScope { id: string; scopeKey: string; locale: string }
export interface DesktopSpeechEvent extends DesktopNotificationScope {
  id: string; scopeKey: string; type: "requesting" | "listening" | "partial" | "processing" | "result" | "error" | "cancelled";
  text?: string; locale?: string; onDevice?: boolean; code?: string; message?: string; detail?: unknown;
}
export interface DesktopNotificationScope { connectionVersion: number; serviceId: string; identityId: string }
export type DesktopNotificationStage = "submitted" | "awaiting_show" | "shown" | "failed" | "outcome_unknown" | "clicked" | "closed";
export interface DesktopNotificationEvent extends DesktopNotificationScope {
  test?: boolean;
  id: string; threadId: string; eventId: string; requestedEventId?: string; dedupeKey: string; route?: string; seq: number;
  status: DesktopNotificationStage; shown: boolean; soundRequested?: boolean; soundDelivery?: "none" | "system-notification" | "app-cue"; code?: string; message?: string;
  history: Array<{ status: DesktopNotificationStage; at: string; code?: string; message?: string }>;
}
export interface DesktopNotificationInput extends DesktopNotificationScope {
  threadId: string; eventId: string; dedupeKey: string; title: string; body: string; wantSound?: boolean; route?: string;
}
export interface DesktopNotificationStatus extends DesktopNotificationScope {
  permission: NotificationPermission | "unsupported"; workspacePermission: NotificationPermission;
  host: "desktop-client"; systemPermission: "unknown" | "default" | "granted" | "denied" | "provisional" | "ephemeral"; code: string;
  systemNotificationSettings?: { authorizationStatus: string; authorizationStatusRaw: number; alertSettingRaw?: number; soundSettingRaw?: number };
  systemPermissionError?: { code: string; message: string; detail?: string };
  delivery?: DesktopNotificationEvent;
}
export interface DesktopSelectedPath { id: string; path: string; name: string; host: "desktop-client"; serverMapped: false }
export interface DesktopEditorOpenResult { opener: "code" | "cursor" | "system"; label: string; path: string }
export interface DesktopWorkspaceGrant {
  grantId: string; threadId: string; workspaceId: string; clientRoot: string; serviceRoot: string;
  host: "desktop-client"; mapping: "user-selected";
}

export interface DesktopUpdateStatus {
  state: "idle" | "checking" | "current" | "available" | "downloading" | "validating" | "ready" | "installing" | "error";
  currentVersion: string; latestVersion?: string; progress?: number; message?: string;
  error?: { code: string; message: string }; canInstall?: boolean; installReason?: string;
  checkedAt?: string; releaseUrl?: string;
  lastInstall?: { state: "complete" | "failed"; version: string; at: string; message: string; code?: string };
}

export interface DesktopQuitRequest {
  token: string;
  active?: number;
  turns?: number;
  runs?: number;
  tasks: Array<{ kind: "turn" | "run"; id: string; title: string }>;
  error?: string;
}

export type DesktopBrowserControlInput = { threadId: string; timeoutMs: number } & DesktopBrowserAction;
export type DesktopBrowserAction = (
  | { action: "wait"; url?: string; selector?: string; text?: string; gone?: boolean }
  | { action: "navigate"; url: string }
  | { action: "history"; direction: "back" | "forward" | "reload" }
  | { action: "read"; mode: "text" | "html" | "elements"; selector?: string | null; offset: number; limit: number }
  | { action: "click"; ref?: number; selector?: string; text?: string; point?: { x: number; y: number } }
  | { action: "type"; ref?: number; selector?: string; text: string; clear: boolean; submit: boolean; submitWhen?: string }
  | { action: "screenshot" }
  | { action: "press"; ref?: number; selector?: string; key: string; modifiers: string[]; repeat: number }
  | { action: "scroll"; ref?: number; selector?: string; direction?: "up" | "down" | "left" | "right"; amount?: number; to?: "top" | "bottom" }
  | { action: "evaluate"; expression: string }
  | { action: "logs"; kind: "console" | "network"; level?: string | null; failed_only: boolean; include_bodies?: boolean; url_contains?: string | null; method?: string | null; offset: number; limit: number }
  | { action: "resize"; width: number; height: number }
);

export interface DesktopPickedElement {
  url: string;
  title: string;
  tag: string;
  selector: string;
  id: string | null;
  classes: string[];
  text: string;
  attributes: Record<string, string>;
  styles: Record<string, string>;
  html: string;
  html_length: number;
  html_truncated: boolean;
  rect: { x: number; y: number; width: number; height: number };
  viewport: { width: number; height: number };
  device_pixel_ratio: number;
  screenshot: { mime: "image/png"; data: string; width: number; height: number } | null;
  screenshot_clipped: boolean;
  screenshot_error?: string | null;
}

export type DesktopCommand = "settings" | "shortcuts" | "new-chat" | "search" | "sidebar" | "reload";

export interface DesktopNavigateEvent {
  route: string;
  source?: string;
  threadId?: string;
  test?: boolean;
  handled?: boolean;
}

export type DesktopNavigateThreadEvent =
  | string
  | {
    threadId: string;
    route?: string;
    source?: string;
    handled?: boolean;
  };

export interface DesktopSharedAttachment {
  id?: string;
  cacheId?: string;
  draftId?: string;
  name: string;
  type: string;
  size: number;
  lastModified?: number;
}

export interface DesktopSharePayload {
  id: string;
  text?: string;
  attachments?: DesktopSharedAttachment[];
  receivedAt?: number;
}

export interface DesktopChatBridge {
  platform?: string;
  setTheme?: (theme: "light" | "dark") => Promise<unknown>;
  setWindowChrome?: (input: { theme: "light" | "dark"; mode?: "system" | "light" | "dark"; title: string }) => Promise<{ canGoBack: boolean; canGoForward: boolean }>;
  windowAction?: (action: "back" | "forward" | "drag" | "zoom" | "close") => Promise<unknown>;
  openWindow?: (input: { route: string }) => Promise<{ windowId: string; route: string }>;
  connect?: (origin:string)=>Promise<DesktopNativeState>;
  connectLocal?: ()=>Promise<DesktopNativeState>;
  configure?: ()=>Promise<DesktopNativeState>;
  resume?: ()=>Promise<DesktopNativeState>;
  saveProfile?: (profile: { id?: string; name: string; uri: string }) => Promise<DesktopNativeState>;
  deleteProfile?: (id: string) => Promise<DesktopNativeState>;
  getChannelStats?: () => Promise<DesktopChannelStats>;
  updates?: { getStatus: () => Promise<DesktopUpdateStatus>; check: () => Promise<DesktopUpdateStatus>; install: () => Promise<DesktopUpdateStatus>; onStatus: (callback: (status: DesktopUpdateStatus) => void) => () => void };
  openExternal?: (url: string) => Promise<unknown>;
  createVisualization?: (input: { threadId: string; html: string }) => Promise<{ id: string; url: string }>;
  releaseVisualization?: (id: string) => Promise<unknown>;
  removeAttachment?: (input: { id: string; draftId: string }) => Promise<unknown>;
  getState?: () => Promise<DesktopNativeState>;
  onState?: (callback: (state: DesktopNativeState) => void) => () => void;
  selectPath?: (input: { kind: "directory" | "file" }) => Promise<DesktopSelectedPath | null>;
  openPath?: (input: { id: string; action: "reveal" | "open" }) => Promise<unknown>;
  selectWorkspaceRoot?: (input: { threadId: string; workspaceId: string; serviceId: string; identityId: string; serviceRoot: string }) => Promise<DesktopWorkspaceGrant | null>;
  openWorkspaceFile?: (input: { grantId: string; threadId: string; workspaceId: string; serviceId: string; identityId: string; relativePath: string; action: "reveal" | "open" }) => Promise<unknown>;
  openWorkspaceInEditor?: (input: { grantId: string; threadId: string; workspaceId: string; serviceId: string; identityId: string; relativePath?: string; line?: number; editor?: string }) => Promise<DesktopEditorOpenResult>;
  setMenuAccelerators?: (input: Record<string, string>) => Promise<Record<string, string>>;
  openPreview?: (input: { surfaceId: string; url: string; rect: { x: number; y: number; width: number; height: number }; threadId: string; reload?: boolean; persistent?: boolean;
    viewport?: { width: number; height: number }; cornerRadius?: number;
    holes?: Array<{ x: number; y: number; width: number; height: number; radius: number }> }) => Promise<{ id: string }>;
  closePreview?: (input: { id?: string; surfaceId?: string; hide?: boolean }) => Promise<unknown>;
  onPreview?: (callback: (event: DesktopPreviewEvent) => void) => () => void;
  presentReportPreview?: (input: { surfaceId: string; rect: { x: number; y: number; width: number; height: number }; payload?: DesktopReportPreviewPayload }) => Promise<void>;
  hideReportPreview?: (surfaceId: string, resetScroll: boolean) => Promise<void>;
  closeReportPreview?: (surfaceId: string) => Promise<void>;
  scrollReportPreview?: (surfaceId: string, ratio: number) => Promise<void>;
  wheelReportPreview?: (surfaceId: string, delta: number) => Promise<void>;
  focusReportPreview?: (surfaceId: string) => Promise<void>;
  pointerReportPreview?: (surfaceId: string, pointer: DesktopReportPointer) => Promise<void>;
  onReportPreview?: (callback: (event: DesktopReportPreviewEvent) => void) => () => void;
  previewAction?: {
    (input: { id: string; action: "pick" }): Promise<DesktopPickedElement | null>;
    (input: { id: string; action: "screenshot" }): Promise<{ mime: "image/png"; data: string; width: number; height: number; url: string; title: string }>;
    (input: { id: string; action: "zoom"; factor: number }): Promise<unknown>;
    (input: { id: string; action: "color-scheme"; scheme: "system" | "light" | "dark" }): Promise<unknown>;
    (input: { id: string; action: "back" | "forward" | "reload" | "stop" | "pick-cancel" | "reload-hard" | "devtools" | "clear-data" }): Promise<unknown>;
  };
  browserControl?: (input: DesktopBrowserControlInput) => Promise<Record<string, unknown>>;
  requestMicrophone?: () => Promise<{ granted: boolean; status?: string; code?: string }>;
  startSpeech?: (input: DesktopSpeechInput) => Promise<{ id: string }>;
  finishSpeech?: (input: { id: string }) => Promise<unknown>;
  stopSpeech?: (input: { id: string }) => Promise<unknown>;
  cancelSpeech?: (input: { id: string }) => Promise<unknown>;
  onSpeech?: (callback: (event: DesktopSpeechEvent) => void) => () => void;
  playNotificationSound?: (input: DesktopNotificationScope & { threadId: string; eventId: string; dedupeKey: string }) => Promise<DesktopNotificationScope & { threadId: string; eventId: string; dedupeKey: string; status: "sound-requested" | "already-requested" | "suppressed"; host: "desktop-client" }>;
  notificationStatus?: (input: DesktopNotificationScope) => Promise<DesktopNotificationStatus>;
  requestNotifications?: (input: DesktopNotificationScope) => Promise<DesktopNotificationStatus>;
  sendNotification?: (input: DesktopNotificationInput) => Promise<DesktopNotificationEvent>;
  testNotification?: (input: DesktopNotificationScope & { wantSound: boolean }) => Promise<DesktopNotificationEvent>;
  setDockBadge?: (input: DesktopDockBadgeInput) => Promise<DesktopDockBadgeResult>;
  getDockBadge?: () => Promise<{ badge: string | null }>;
  onNotification?: (callback: (event: DesktopNotificationEvent) => void) => () => void;
  openPermissionSettings?: (kind: "microphone" | "speechRecognition" | "notifications") => Promise<unknown>;
  cacheAttachment?: (input: { data: ArrayBuffer; name: string; type: string; lastModified: number; draftId: string }) => Promise<{ id: string; name: string; type: string; size: number }>;
  restoreAttachment?: (input: { id: string; draftId: string }) => Promise<{ data: ArrayBuffer; name: string; type: string; lastModified: number }>;
  terminalOpen?: (input: { threadId: string; path: string }) => Promise<{ id: string }>;
  terminalSend?: (id: string, data: string) => Promise<unknown>;
  terminalClose?: (id: string) => Promise<unknown>;
  onTerminal?: (callback: (event: DesktopTerminalEvent) => void) => () => void;
  acknowledgeClose?: (input: { token: string; persisted: boolean; error?: string }) => Promise<unknown>;
  setVisibleThreads?: (threadIds: string[]) => Promise<unknown>;
  onCommand?: (callback: (command: { name: DesktopCommand }) => void) => () => void;
  onNavigate?: (callback: (event: DesktopNavigateEvent) => boolean | void) => () => void;
  onNavigateThread?: (callback: (event: DesktopNavigateThreadEvent) => boolean | void) => () => void;
  consumePendingShare?: () => Promise<DesktopSharePayload | null>;
  onSharePayload?: (callback: (payload: DesktopSharePayload) => void) => () => void;
  onBeforeClose?: (callback: (event: { token: string }) => void) => () => void;
  onQuitRequested?: (callback: (request: DesktopQuitRequest | null) => void) => () => void;
  getQuitRequest?: () => Promise<DesktopQuitRequest | null>;
  replyQuit?: (input: { token: string; confirmed: boolean }) => Promise<unknown>;
}

function desktopError(value: unknown): unknown {
  if (!value || typeof value !== "object" || (value as Record<string, unknown>).__mutekiDesktopError !== true) return value;
  const fields: Record<string, unknown> = { ...(value as Record<string, unknown>) };
  delete fields.__mutekiDesktopError;
  return Object.assign(new Error(String(fields.message || "桌面操作失败。")), fields);
}

const rehydratedBridges = new WeakMap<object, unknown>();

export function rehydrateDesktopBridge<T>(raw: T): T {
  if (!raw || typeof raw !== "object") return raw;
  const cached = rehydratedBridges.get(raw as object);
  if (cached) return cached as T;
  const bridge: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(raw as Record<string, unknown>)) {
    bridge[key] = typeof value === "function"
      ? (...args: unknown[]) => {
        const result = (value as (...input: unknown[]) => unknown)(...args);
        return result instanceof Promise || (result && typeof (result as PromiseLike<unknown>).then === "function")
          ? Promise.resolve(result).catch((error: unknown) => { throw desktopError(error); })
          : result;
      }
      : value && typeof value === "object" ? rehydrateDesktopBridge(value) : value;
  }
  rehydratedBridges.set(raw as object, bridge);
  return bridge as T;
}

export function desktopChatBridge(): DesktopChatBridge | undefined {
  if (typeof window === "undefined") return undefined;
  return rehydrateDesktopBridge((window as Window & { mutekiDesktop?: DesktopChatBridge }).mutekiDesktop);
}

export function isAndroidClient(state?: DesktopNativeState | null): boolean {
  return state?.platform === "android" || desktopChatBridge()?.platform === "android";
}

export type TerminalSocket = Pick<WebSocket, "send" | "close" | "onopen" | "onmessage" | "onclose" | "onerror"> & { readyState: number };

export function nativeTerminalSocket(bridge: DesktopChatBridge, threadId: string, path: string): TerminalSocket {
  if (!bridge.terminalOpen || !bridge.terminalSend || !bridge.terminalClose || !bridge.onTerminal) {
    throw new Error("desktop.terminal.unavailable: 桌面终端传输未配置");
  }
  let id = "";
  let closed = false;
  const pending: DesktopTerminalEvent[] = [];
  const reportError = (error: unknown) => socket.onerror?.call(socket as WebSocket, new ErrorEvent("error", { message: error instanceof Error ? error.message : String(error), error }));
  const socket: TerminalSocket = {
    readyState: 0,
    onopen: null, onmessage: null, onclose: null, onerror: null,
    send(data) {
      if (socket.readyState !== 1 || !id || typeof data !== "string") throw new Error("desktop.terminal.not_open: 终端尚未连接");
      void bridge.terminalSend!(id, data).catch(reportError);
    },
    close() {
      if (closed) return;
      closed = true;
      socket.readyState = 3;
      unsubscribe();
      if (id) void bridge.terminalClose!(id).catch(reportError);
    },
  };
  const deliver = (event: DesktopTerminalEvent) => {
    if (closed || event.id !== id) return;
    if (event.type === "open") {
      socket.readyState = 1;
      socket.onopen?.call(socket as WebSocket, new Event("open"));
    } else if (event.type === "message") {
      socket.onmessage?.call(socket as WebSocket, new MessageEvent("message", { data: event.data || "" }));
    } else if (event.type === "error") {
      reportError(event.message || "desktop.terminal.transport_error");
    } else {
      socket.readyState = 3;
      socket.onclose?.call(socket as WebSocket, new CloseEvent("close", { code: typeof event.code === "number" ? event.code : 1000, reason: event.message || "" }));
      closed = true;
      unsubscribe();
    }
  };
  const unsubscribe = bridge.onTerminal((event) => {
    if (!id) pending.push(event);
    else deliver(event);
  });
  void bridge.terminalOpen({ threadId, path }).then((opened) => {
    if (!opened || typeof opened.id !== "string" || !opened.id) throw new Error("desktop.terminal.invalid_reply: 终端连接缺少身份");
    id = opened.id;
    if (closed) {
      void bridge.terminalClose!(id).catch(reportError);
      return;
    }
    for (const event of pending) deliver(event);
    pending.length = 0;
  }).catch((error) => {
    socket.readyState = 3;
    reportError(error);
    unsubscribe();
  });
  return socket;
}
