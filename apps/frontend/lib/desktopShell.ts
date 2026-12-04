"use client";

import { usePathname, useRouter } from "@/lib/navigation";
import { useEffect, useRef, useState } from "react";
import { DEFAULT_SETTINGS_PAGE } from "@/components/settings/catalog";
import { subscribeNativeShare } from "@/lib/androidShare";
import { desktopChatBridge, type DesktopCommand, type DesktopNavigateEvent, type DesktopNavigateThreadEvent } from "@/lib/desktopChatBridge";
import { flushConversationPersistence } from "@/lib/conversationPersistence";
import { refreshUiPreferences } from "@/lib/uiPreferences";
import { shouldSkipNotificationNavigation } from "@/lib/threadRoute";

export interface DesktopBeforeCloseDetail { token: string; handled: boolean }

export { isThreadVisibleInShell, reportVisibleThread } from "./visibleThreads";

function conversationRoute(pathname: string): boolean {
  return pathname === "/chat" || pathname.startsWith("/chat/") || pathname === "/src" || pathname.startsWith("/src/");
}

function isSafeInternalRoute(route: unknown): route is string {
  return typeof route === "string" && route.startsWith("/") && !route.startsWith("//") && !route.includes("\\");
}

export function useDesktopShell(): number {
  const router = useRouter();
  const pathname = usePathname();
  const [reloadKey, setReloadKey] = useState(0);
  const latest = useRef({ router, pathname });
  latest.current = { router, pathname };
  useEffect(() => {
    const bridge = desktopChatBridge();
    if (!bridge) return;
    const offCommand = bridge.onCommand?.(({ name }: { name: DesktopCommand }) => {
      const { router, pathname } = latest.current;
      if (name === "settings") router.push(`/settings/${DEFAULT_SETTINGS_PAGE}`);
      else if (name === "shortcuts") router.push("/settings/shortcuts");
      else if (name === "reload") { void refreshUiPreferences(); setReloadKey((value) => value + 1); }
      else if (name === "sidebar" || conversationRoute(pathname)) window.dispatchEvent(new CustomEvent("muteki:command", { detail: { name } }));
      else router.push("/chat");
    });
    let lastRoute = "";
    let lastRouteAt = 0;
    const navigateInternal = (route: string, source?: string): boolean => {
      if (!isSafeInternalRoute(route)) return false;
      const now = Date.now();
      if (lastRoute === route && now - lastRouteAt < 500) return true;
      lastRoute = route;
      lastRouteAt = now;
      const current = `${window.location.pathname}${window.location.search}${window.location.hash}`;
      const skip = source === "notification"
        ? shouldSkipNotificationNavigation(window.location.pathname, current, route)
        : current === route;
      if (!skip) latest.current.router.push(route);
      return true;
    };
    const offNavigate = bridge.onNavigate?.((event: DesktopNavigateEvent) => {
      if (!isSafeInternalRoute(event?.route)) return false;
      event.handled = true;
      return navigateInternal(event.route, event.source);
    });
    const offNavigateThread = bridge.onNavigateThread?.((event: DesktopNavigateThreadEvent) => {
      const threadId = typeof event === "string"
        ? event.trim()
        : typeof event?.threadId === "string" ? event.threadId.trim() : "";
      const rawRoute = typeof event === "object" && event && isSafeInternalRoute(event.route)
        ? event.route
        : threadId ? `/chat/${encodeURIComponent(threadId)}` : "";
      if (!isSafeInternalRoute(rawRoute)) return false;
      if (typeof event === "object" && event) event.handled = true;
      const source = typeof event === "object" && event?.source ? event.source : "notification";
      return navigateInternal(rawRoute, source);
    });
    const offShare = subscribeNativeShare(() => {
      if (!conversationRoute(latest.current.pathname)) {
        latest.current.router.push("/chat");
      }
    });
    const reload = () => { void refreshUiPreferences(); setReloadKey(value => value + 1); };
    window.addEventListener("muteki:reload", reload);
    const offClose = bridge.onBeforeClose?.(({ token }) => {
      const detail: DesktopBeforeCloseDetail = { token, handled: false };
      window.dispatchEvent(new CustomEvent("muteki:before-close", { detail }));
      if (detail.handled || !bridge.acknowledgeClose) return;
      void flushConversationPersistence()
        .catch((error: unknown) => ({ persisted: false, error: error instanceof Error ? error.message : String(error) }))
        .then((result) => bridge.acknowledgeClose!({ token, ...result }))
        .catch((error: unknown) => console.error("desktop close acknowledgement failed", error));
    });
    return () => { offCommand?.(); offNavigate?.(); offNavigateThread?.(); offShare(); offClose?.(); window.removeEventListener("muteki:reload", reload); };
  }, []);
  return reloadKey;
}
