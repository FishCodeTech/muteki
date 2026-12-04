"use client";

import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import {
  desktopChatBridge,
  isAndroidClient,
  type DesktopChannelStats,
  type DesktopChannelTransport,
  type DesktopNativeState,
} from "@/lib/desktopChatBridge";
import { APP_NAME } from "@/lib/brand";
import { usePathname } from "@/lib/navigation";
import { admitsConnectionOwner } from "@/lib/requestOwnership";
import { currentAuthGeneration, invalidateAuth, resetAuthForServiceChange } from "@/lib/serviceAuth";
import { readThemePreference, subscribeThemePreference } from "@/lib/themePreference";
import { DesktopTitlebar, type DesktopHeaderSlotKey, type DesktopHeaderSlots } from "@/components/DesktopTitlebar";
import { Badge, Button, Dialog, IconButton, TextField } from "@muteki/ui";

const EMPTY_HEADER_SLOTS: DesktopHeaderSlots = { chat: null, src: null, default: null };
const MOBILE_TITLES: Record<string, string> = { chat: "对话", ctf: "CTF 工作台", run: "CTF 工作台", solve: "CTF 工作台", pentest: "渗透测试", src: "SRC 赏金", competitions: "比赛", usage: "全局用量", settings: "设置" };

function AndroidWindowChromeSync() {
  const pathname = usePathname();
  const title = MOBILE_TITLES[pathname.split("/")[1]] || APP_NAME;
  useEffect(() => {
    const bridge = desktopChatBridge();
    if (!bridge?.setWindowChrome && !bridge?.setTheme) return;
    const sync = () => {
      const theme = document.documentElement.dataset.theme === "light" ? "light" : "dark";
      const mode = readThemePreference();
      void bridge.setTheme?.(theme).catch(() => {});
      void bridge.setWindowChrome?.({ theme, mode, title }).catch(() => {});
    };
    sync();
    const observer = new MutationObserver(sync);
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
    const stopThemePref = subscribeThemePreference(sync);
    return () => { observer.disconnect(); stopThemePref(); };
  }, [title, pathname]);
  return null;
}

function uriTransportBadge(uri: string): string {
  const lower = uri.trim().toLowerCase();
  if (lower.startsWith("muteki+quic://")) return "QUIC";
  if (lower.startsWith("muteki+tls://")) return "TLS";
  if (lower.startsWith("muteki+tcp://")) return "TCP";
  if (lower.startsWith("muteki+wss://")) return "WSS";
  if (lower.startsWith("muteki+ws://")) return "WS";
  if (lower.startsWith("muteki+unix://")) return "Unix";
  if (lower.startsWith("muteki+pipe://")) return "管道";
  if (lower.startsWith("https://")) return "HTTPS";
  if (lower.startsWith("http://")) return "HTTP";
  return "通道";
}

type DesktopChrome = {
  native: boolean;
  platform?: string;
  origin: string;
  connected: boolean;
  connectionMode?: "local" | "external";
  channelTransport?: DesktopChannelTransport;
  channelStats?: DesktopChannelStats;
  headerSlot: HTMLElement | null;
  headerSlots: DesktopHeaderSlots;
  sidebarExpanded: boolean;
  setSidebarExpanded: (expanded: boolean) => void;
  configure: () => void;
  help: () => void;
};
function sameChannelStats(a: DesktopChannelStats | undefined, b: DesktopChannelStats | undefined): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.transport === b.transport
    && a.txRawBytes === b.txRawBytes
    && a.txWireBytes === b.txWireBytes
    && a.rxRawBytes === b.rxRawBytes
    && a.rxWireBytes === b.rxWireBytes
    && a.activeStreams === b.activeStreams
    && a.lastRttMs === b.lastRttMs;
}

const DesktopChromeContext = createContext<DesktopChrome | null>(null);
export const useDesktopChrome = () => useContext(DesktopChromeContext);

export function DesktopConnection({ children }: { children: ReactNode }) {
  const [ready, setReady] = useState(false);
  const [native, setNative] = useState(false);
  const [snapshot, setSnapshot] = useState<DesktopNativeState | null>(null);
  const [liveStats, setLiveStats] = useState<DesktopChannelStats | undefined>(undefined);
  const [origin, setOrigin] = useState("");
  const [profileName, setProfileName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [headerSlots, setHeaderSlots] = useState<DesktopHeaderSlots>(EMPTY_HEADER_SLOTS);
  const setHeaderSlot = useCallback((key: DesktopHeaderSlotKey, element: HTMLDivElement | null) => {
    setHeaderSlots(current => current[key] === element ? current : { ...current, [key]: element });
  }, []);
  const [sidebarExpanded, setSidebarExpanded] = useState(true);
  const [helpOpen, setHelpOpen] = useState(false);
  const snapshotRef = useRef<DesktopNativeState | null>(null);
  const mountedRef = useRef(true);
  const stateEventsRef = useRef(0);
  const acceptSnapshot = (next: DesktopNativeState, replaceOrigin = false) => {
    if (!mountedRef.current) return;
    const previous = snapshotRef.current;
    if (!admitsConnectionOwner(previous, next)) return;
    snapshotRef.current = next;
    const beforeAuthGen = currentAuthGeneration();
    if (next.origin && typeof next.transportOrigin === "string") resetAuthForServiceChange(next.origin, next.transportOrigin);
    if (
      previous
      && next.connectionVersion
      && previous.connectionVersion
      && next.connectionVersion > previous.connectionVersion
      && currentAuthGeneration() === beforeAuthGen
    ) {
      invalidateAuth("service_changed");
    }
    setSnapshot(next);
    if (next.channelStats) {
      setLiveStats((current) => sameChannelStats(current, next.channelStats) ? current : next.channelStats);
    }
    setOrigin(current => replaceOrigin ? next.origin || current : current || next.origin || "");
    setReady(true);
  };
  useEffect(() => {
    mountedRef.current = true;
    const bridge = desktopChatBridge();
    if (!bridge?.getState) { setReady(true); return; }
    setNative(true);
    let active = true;
    const accept = (state: DesktopNativeState) => {
      if (!active) return;
      stateEventsRef.current += 1;
      acceptSnapshot(state);
    };
    const off = bridge.onState?.(accept);
    void bridge.getState().then((state) => {
      if (active && (stateEventsRef.current === 0 || (state.connectionVersion ?? 0) > (snapshotRef.current?.connectionVersion ?? 0))) acceptSnapshot(state);
    }).catch(cause => { if (active && stateEventsRef.current === 0) { setError(String(cause?.message || cause)); setReady(true); } });
    return () => { active = false; mountedRef.current = false; off?.(); };
  }, []);

  useEffect(() => {
    if (!native || snapshot?.status !== "connected" || snapshot?.configuring) return;
    const bridge = desktopChatBridge();
    if (!bridge?.getChannelStats) return;
    let active = true;
    let timer: number | null = null;
    const canPoll = () => !document.hidden && document.hasFocus();
    const poll = () => {
      if (!active || !canPoll()) return;
      void bridge.getChannelStats?.().then((stats) => {
        if (active && stats) {
          setLiveStats((current) => sameChannelStats(current, stats) ? current : stats);
        }
      }).catch(() => {});
    };
    const start = () => {
      if (!canPoll()) return;
      poll();
      if (timer === null) timer = window.setInterval(poll, 5000);
    };
    const stop = () => {
      if (timer !== null) {
        window.clearInterval(timer);
        timer = null;
      }
    };
    const sync = () => {
      if (canPoll()) start();
      else stop();
    };
    sync();
    window.addEventListener("focus", sync);
    window.addEventListener("blur", sync);
    document.addEventListener("visibilitychange", sync);
    return () => {
      active = false;
      stop();
      window.removeEventListener("focus", sync);
      window.removeEventListener("blur", sync);
      document.removeEventListener("visibilitychange", sync);
    };
  }, [native, snapshot?.status, snapshot?.configuring]);

  const performRef = useRef<(operation: "connect" | "local" | "configure" | "resume", targetUri?: string) => Promise<void>>(async () => {});
  const perform = async (operation: "connect" | "local" | "configure" | "resume", targetUri?: string) => {
    const bridge = desktopChatBridge(); if (!bridge || busy) return;
    setBusy(true); setError("");
    const eventGeneration = stateEventsRef.current;
    try {
      const nextTarget = targetUri ?? origin;
      if (targetUri) setOrigin(targetUri);
      const method = operation === "local" ? bridge.connectLocal : operation === "connect" ? () => bridge.connect?.(nextTarget) : bridge[operation];
      if (!method) throw new Error("桌面服务连接接口尚未就绪");
      const state = await method();
      if (state && (eventGeneration === stateEventsRef.current || (state.connectionVersion ?? 0) > (snapshotRef.current?.connectionVersion ?? 0))) {
        acceptSnapshot(state, true);
      }
    } catch (cause) { if (mountedRef.current && eventGeneration === stateEventsRef.current) setError(cause instanceof Error ? cause.message : String((cause as { message?: string })?.message || cause)); }
    finally { setBusy(false); }
  };
  performRef.current = perform;
  const openConfigure = useCallback(() => { void performRef.current("configure"); }, []);
  const openHelp = useCallback(() => { setHelpOpen(true); }, []);
  const bridge = desktopChatBridge();
  const android = isAndroidClient(snapshot);
  const platform = snapshot?.platform || bridge?.platform;
  const effectiveStats = liveStats ?? snapshot?.channelStats;
  const chromeValue = useMemo<DesktopChrome>(() => ({
    native: true,
    platform,
    origin: snapshot?.origin || "",
    connected: snapshot?.status === "connected",
    connectionMode: snapshot?.connectionMode,
    channelTransport: snapshot?.channelTransport,
    channelStats: effectiveStats,
    headerSlot: android ? null : headerSlots.default,
    headerSlots: android ? EMPTY_HEADER_SLOTS : headerSlots,
    sidebarExpanded,
    setSidebarExpanded,
    configure: openConfigure,
    help: openHelp,
  }), [
    platform,
    android,
    snapshot?.origin,
    snapshot?.status,
    snapshot?.connectionMode,
    snapshot?.channelTransport,
    effectiveStats,
    headerSlots,
    sidebarExpanded,
    openConfigure,
    openHelp,
  ]);

  const handleSaveProfile = async () => {
    const bridge = desktopChatBridge();
    if (!bridge?.saveProfile || busy || !origin.trim()) return;
    setBusy(true); setError("");
    try {
      const name = profileName.trim() || origin.trim();
      const state = await bridge.saveProfile({ name, uri: origin.trim() });
      if (state) acceptSnapshot(state, false);
      setProfileName("");
    } catch (cause) {
      if (mountedRef.current) setError(cause instanceof Error ? cause.message : String((cause as { message?: string })?.message || cause));
    } finally {
      setBusy(false);
    }
  };

  const handleDeleteProfile = async (id: string) => {
    const bridge = desktopChatBridge();
    if (!bridge?.deleteProfile || busy) return;
    setBusy(true); setError("");
    try {
      const state = await bridge.deleteProfile(id);
      if (state) acceptSnapshot(state, false);
    } catch (cause) {
      if (mountedRef.current) setError(cause instanceof Error ? cause.message : String((cause as { message?: string })?.message || cause));
    } finally {
      setBusy(false);
    }
  };

  if (!ready) return <div role="status" style={{ padding: "max(32px, env(safe-area-inset-top, 0px)) 24px 32px" }}>正在连接工作台…</div>;
  if (!native) return <>{children}</>;
  const configuring = snapshot?.configuring || !snapshot;
  const localAvailable = snapshot?.localAvailable !== false;
  const profiles = snapshot?.profiles ?? [];
  const canSaveProfile = Boolean(bridge?.saveProfile);
  const canDeleteProfile = Boolean(bridge?.deleteProfile);
  const connectionKey = `${snapshot?.serviceId}:${snapshot?.identityId}:${snapshot?.connectionVersion}`;
  return <DesktopChromeContext.Provider value={chromeValue}>
    <div className="desktop-window" data-platform={android ? "android" : undefined}>
      {android ? (
        <>
          <AndroidWindowChromeSync />
          {!configuring && snapshot?.status !== "connected" ? (
            <div className="desktop-mobile-reconnect-bar" role="status" data-testid="android-reconnect-bar">
              <span className="desktop-transport-dot" data-connected="false" aria-hidden="true" />
              <span className="desktop-mobile-reconnect-text">{snapshot?.message || "未连接到远程 Muteki 服务"}</span>
              <Button type="button" size="sm" variant="secondary" disabled={busy} onClick={openConfigure}>
                连接工作台
              </Button>
            </div>
          ) : null}
        </>
      ) : (
        <DesktopTitlebar
          setHeaderSlot={setHeaderSlot}
          configuring={configuring}
          sidebarExpanded={sidebarExpanded}
          connected={snapshot?.status === "connected"}
          onConfigure={openConfigure}
        />
      )}
      <div className="desktop-window-content" key={connectionKey} inert={configuring || undefined} aria-hidden={configuring || undefined}>{children}</div>
    </div>
    <Dialog
      open={configuring}
      title={android ? "连接远程工作台" : "打开你的工作台"}
      description={localAvailable ? "通过应用内管道使用本机服务，或通过单一字节流通道连接远程服务。" : "通过单一字节流通道连接远程 Muteki 服务。"}
      size="sm"
      className="cx-root"
      dismissable={!!snapshot && !busy}
      hideClose={!snapshot || busy}
      onOpenChange={open => { if (!open && snapshot) void perform("resume"); }}
      footer={<>
        {snapshot && <Button type="button" variant="ghost" disabled={busy} onClick={() => void perform("resume")}>返回原工作台</Button>}
        <Button type="submit" form="desktop-connection-form" variant="primary" loading={busy} disabled={busy}>{busy ? "正在连接…" : "连接工作台"}</Button>
      </>}
    >
      <div className="flex flex-col gap-4">
        {!android || localAvailable ? (
          <div className="flex flex-col gap-2">
            <Button variant="secondary" disabled={busy || !localAvailable} onClick={() => void perform("local")}>本机工作台 · 应用内管道</Button>
            <p className="text-cx-xs text-cx-fg-3">
              {localAvailable
                ? "通过零序列化本地字节流管道连接此 App 配套的本机服务与数据。"
                : "当前以纯客户端模式（--client）启动，本机工作台不可用，请连接远程 Muteki 服务。"}
            </p>
          </div>
        ) : null}

        {profiles.length > 0 ? (
          <div className="flex flex-col gap-2">
            <div className="text-cx-xs font-medium text-cx-fg-2">已保存的远程配置</div>
            <div className="flex flex-col gap-1.5">
              {profiles.map((profile) => (
                <div key={profile.id} className="flex items-center justify-between gap-2 rounded-lg border border-cx-border-subtle px-3 py-2">
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => void perform("connect", profile.uri)}
                    className="flex min-w-0 flex-1 flex-col items-start gap-0.5 text-left hover:opacity-85 disabled:opacity-50"
                  >
                    <span className="flex w-full items-center gap-1.5 text-cx-sm font-medium text-cx-fg">
                      <Badge tone="neutral">{uriTransportBadge(profile.uri)}</Badge>
                      <span className="truncate">{profile.name}</span>
                    </span>
                    <span className="w-full truncate font-cx-mono text-cx-xs text-cx-fg-3">{profile.uri}</span>
                  </button>
                  {canDeleteProfile ? (
                    <IconButton
                      size="sm"
                      variant="ghost"
                      icon="trash"
                      label={`删除配置 ${profile.name}`}
                      disabled={busy}
                      onClick={() => void handleDeleteProfile(profile.id)}
                    />
                  ) : null}
                </div>
              ))}
            </div>
          </div>
        ) : null}

        <form id="desktop-connection-form" className="flex flex-col gap-3" onSubmit={event => { event.preventDefault(); void perform("connect"); }}>
          <TextField
            id="desktop-service-origin"
            label={android ? "远程服务地址" : "或连接已有服务"}
            type="text"
            required
            autoComplete="url"
            value={origin}
            onChange={event => setOrigin(event.target.value)}
            disabled={busy}
            placeholder="muteki+quic://host:9443?pin=sha256:..."
            description={android
              ? "支持 muteki+quic://、muteki+tls://、muteki+tcp://、muteki+wss://、muteki+ws:// 及 HTTP(S)。连接失败时保留原工作台。"
              : "支持 muteki+quic://、muteki+tls://、muteki+tcp://、muteki+wss://、muteki+ws://、muteki+unix:// 及 HTTP(S)。连接失败时保留原工作台。"}
          />
          {canSaveProfile ? (
            <div className="flex items-end gap-2">
              <div className="min-w-0 flex-1">
                <TextField
                  id="desktop-profile-name"
                  label="配置名称（可选）"
                  type="text"
                  value={profileName}
                  onChange={event => setProfileName(event.target.value)}
                  disabled={busy}
                  placeholder="例如：实验室集群"
                />
              </div>
              <Button
                type="button"
                variant="secondary"
                size="md"
                disabled={busy || !origin.trim()}
                onClick={() => void handleSaveProfile()}
              >
                保存配置
              </Button>
            </div>
          ) : null}
          {(error || snapshot?.message) && <p role="alert" className="whitespace-pre-wrap text-cx-xs text-cx-danger">{error || snapshot?.message}</p>}
        </form>
      </div>
    </Dialog>
    <Dialog open={helpOpen} onOpenChange={setHelpOpen} title={android ? "Muteki 远程客户端" : "Muteki Desktop"} size="sm" className="cx-root" footer={<Button variant="secondary" onClick={() => setHelpOpen(false)}>返回工作台</Button>}>
        <div className="flex flex-col gap-2 text-cx-sm text-cx-fg-2">
          {android ? (
            <>
              <p>Android 端通过单一字节流通道远程连接桌面或服务器上的 Muteki 服务，用于远程下发指令并实时查看流式输出与审批请求。</p>
              <p>点击左侧导航栏的连接按钮或顶部状态条即可切换远程服务。</p>
            </>
          ) : (
            <>
              <p>对话、搜索和设置在本地窗口运行，并通过单一字节流通道与执行服务通信。预览在隔离的页面中打开；项目路径需要区分桌面客户端和服务端宿主。</p>
              <p>使用左侧导航切换工作区，通过标题栏通道胶囊或服务连接入口选择本机管道或远程服务。</p>
            </>
          )}
        </div>
    </Dialog>
  </DesktopChromeContext.Provider>;
}
