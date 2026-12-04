"use client";

import {
  createContext,
  useContext,
  useEffect,
  useMemo,
  useSyncExternalStore,
  useTransition,
  type AnchorHTMLAttributes,
  type MouseEvent,
  type ReactNode,
} from "react";
import { isSameAppOrigin, resolveAppUrl } from "./appOrigin";

type LocationSnapshot = {
  pathname: string;
  search: string;
  hash: string;
};

type NavigateOptions = {
  scroll?: boolean;
};

type Router = {
  push: (href: string, options?: NavigateOptions) => void;
  replace: (href: string, options?: NavigateOptions) => void;
  back: () => void;
  forward: () => void;
  refresh: () => void;
  prefetch: (href?: string) => void;
};

const EMPTY_SNAPSHOT: LocationSnapshot = {
  pathname: "/",
  search: "",
  hash: "",
};

const listeners = new Set<() => void>();
let currentSnapshot: LocationSnapshot = readLocation();
let historyPatched = false;
let notifyQueued = false;

function readLocation(): LocationSnapshot {
  if (typeof window === "undefined") return EMPTY_SNAPSHOT;
  return {
    pathname: window.location.pathname || "/",
    search: window.location.search || "",
    hash: window.location.hash || "",
  };
}

function notifyNow(): void {
  const next = readLocation();
  if (
    next.pathname === currentSnapshot.pathname &&
    next.search === currentSnapshot.search &&
    next.hash === currentSnapshot.hash
  ) {
    return;
  }
  currentSnapshot = next;
  listeners.forEach((listener) => listener());
}

function scheduleNotify(): void {
  if (notifyQueued) return;
  notifyQueued = true;
  queueMicrotask(() => {
    notifyQueued = false;
    notifyNow();
  });
}

function ensurePatched(): void {
  if (historyPatched || typeof window === "undefined") return;
  historyPatched = true;
  const originalPush = window.history.pushState.bind(window.history);
  const originalReplace = window.history.replaceState.bind(window.history);
  window.history.pushState = function (
    data: unknown,
    unused: string,
    url?: string | URL | null,
  ) {
    originalPush(data, unused, url);
    scheduleNotify();
  };
  window.history.replaceState = function (
    data: unknown,
    unused: string,
    url?: string | URL | null,
  ) {
    originalReplace(data, unused, url);
    scheduleNotify();
  };
  window.addEventListener("popstate", notifyNow);
  window.addEventListener("hashchange", notifyNow);
}

function subscribe(listener: () => void): () => void {
  ensurePatched();
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

function getSnapshot(): LocationSnapshot {
  if (typeof window === "undefined") return EMPTY_SNAPSHOT;
  const pathname = window.location.pathname || "/";
  const search = window.location.search || "";
  const hash = window.location.hash || "";
  if (
    pathname !== currentSnapshot.pathname ||
    search !== currentSnapshot.search ||
    hash !== currentSnapshot.hash
  ) {
    currentSnapshot = { pathname, search, hash };
  }
  return currentSnapshot;
}

function getServerSnapshot(): LocationSnapshot {
  return EMPTY_SNAPSHOT;
}

function navigate(
  href: string,
  replace: boolean,
  options?: NavigateOptions,
): void {
  if (typeof window === "undefined") return;
  ensurePatched();
  const target = resolveAppUrl(href);
  if (!isSameAppOrigin(target)) {
    if (replace) window.location.replace(target.href);
    else window.location.assign(target.href);
    return;
  }
  const nextUrl = `${target.pathname}${target.search}${target.hash}`;
  if (replace) {
    window.history.replaceState(null, "", nextUrl);
  } else {
    window.history.pushState(null, "", nextUrl);
  }
  if (options?.scroll !== false) {
    if (target.hash) {
      const id = decodeURIComponent(target.hash.slice(1));
      document.getElementById(id)?.scrollIntoView();
    } else {
      window.scrollTo(0, 0);
    }
  }
}

export const RouteParamsContext = createContext<Record<string, string | string[]>>({});
const LinkStatusContext = createContext<{ pending: boolean }>({ pending: false });

export function NavigationProvider({ children }: { children: ReactNode }) {
  useEffect(() => {
    ensurePatched();
    notifyNow();
  }, []);
  return <>{children}</>;
}

export function usePathname(): string {
  return useSyncExternalStore(subscribe, getSnapshot, getServerSnapshot).pathname;
}

export function useSearchParams(): URLSearchParams {
  const search = useSyncExternalStore(subscribe, getSnapshot, getServerSnapshot).search;
  return useMemo(() => new URLSearchParams(search), [search]);
}

export function useParams<
  T extends Record<string, string | string[] | undefined> = Record<string, string>,
>(): T {
  return useContext(RouteParamsContext) as T;
}

export function useRouter(): Router {
  return useMemo(
    () => ({
      push: (href: string, options?: NavigateOptions) => navigate(href, false, options),
      replace: (href: string, options?: NavigateOptions) => navigate(href, true, options),
      back: () => window.history.back(),
      forward: () => window.history.forward(),
      refresh: () => window.location.reload(),
      prefetch: () => {},
    }),
    [],
  );
}

export function useLinkStatus(): { pending: boolean } {
  return useContext(LinkStatusContext);
}

export interface LinkProps extends Omit<AnchorHTMLAttributes<HTMLAnchorElement>, "href"> {
  href: string;
  replace?: boolean;
  scroll?: boolean;
  prefetch?: boolean;
}

export default function Link({
  href,
  replace = false,
  scroll,
  prefetch: _prefetch,
  onClick,
  target,
  download,
  children,
  ...rest
}: LinkProps) {
  const [pending, startTransition] = useTransition();

  const handleClick = (event: MouseEvent<HTMLAnchorElement>) => {
    onClick?.(event);
    if (
      event.defaultPrevented ||
      event.button !== 0 ||
      event.metaKey ||
      event.ctrlKey ||
      event.shiftKey ||
      event.altKey ||
      download !== undefined ||
      (target && target !== "_self")
    ) {
      return;
    }
    const resolved = resolveAppUrl(href);
    if (!isSameAppOrigin(resolved)) {
      return;
    }
    event.preventDefault();
    startTransition(() => {
      navigate(`${resolved.pathname}${resolved.search}${resolved.hash}`, replace, {
        scroll,
      });
    });
  };

  return (
    <LinkStatusContext.Provider value={{ pending }}>
      <a
        href={href}
        target={target}
        download={download}
        onClick={handleClick}
        {...rest}
      >
        {children}
      </a>
    </LinkStatusContext.Provider>
  );
}

export function ClientRedirect({ to }: { to: string }) {
  const router = useRouter();
  useEffect(() => {
    router.replace(to);
  }, [router, to]);
  return null;
}
