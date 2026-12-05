"use client";

import {
  Component,
  lazy,
  Suspense,
  useEffect,
  useMemo,
  type ErrorInfo,
  type ReactNode,
} from "react";
import WorkspaceError from "@/app/error";
import { errorLogFields } from "@/components/WorkspaceBoundary";
import NotFound from "@/app/not-found";
import HomePage from "@/app/page";
import { DEFAULT_SETTINGS_PAGE } from "@/components/settings/catalog";
import { APP_NAME } from "@/lib/brand";
import {
  ClientRedirect,
  RouteParamsContext,
  usePathname,
  useSearchParams,
} from "@/lib/navigation";

const RunWorkbench = lazy(() => import("@/components/RunWorkbench"));
const PentestWorkbench = lazy(() =>
  import("@/components/RunWorkbench").then((m) => ({ default: m.PentestWorkbench })),
);
const CtfReportsWorkbench = lazy(() =>
  import("@/components/RunWorkbench").then((m) => ({ default: m.CtfReportsWorkbench })),
);
const PentestReportsWorkbench = lazy(() =>
  import("@/components/RunWorkbench").then((m) => ({ default: m.PentestReportsWorkbench })),
);
const CtfWorkerSettingsPage = lazy(() => import("@/app/ctf/workers/page"));
const PentestWorkerSettingsPage = lazy(() => import("@/app/pentest/workers/page"));
const CollaborationPage = lazy(() => import("@/app/run/[id]/collaboration/page"));
const RunSideChatPage = lazy(() => import("@/app/run/[id]/side/[thread]/page"));
const CompetitionCenterPage = lazy(() => import("@/app/competitions/page"));
const CompetitionPage = lazy(() => import("@/app/competitions/[id]/page"));
const SettingsLayout = lazy(() => import("@/app/settings/layout"));
const SettingsPageRoute = lazy(() => import("@/app/settings/[page]/page"));
const SharedConversationPage = lazy(() => import("@/app/share/[id]/page"));
const UsagePage = lazy(() => import("@/app/usage/page"));
const NativeReportPreviewPage = lazy(() => import("@/app/native-report-preview/page"));
const StudioPrototypeLayout = lazy(() => import("@/app/studio-prototype/layout"));
const DevUiPage = lazy(() => import("@/app/dev/ui/page"));
const DevRunTracePage = lazy(() => import("@/app/dev/run-trace/page"));
const DevChatMotionPage = lazy(() => import("@/app/dev/chat-motion/page"));
const DevBotPage = lazy(() => import("@/app/dev/bot/page"));

const DEFAULT_TITLE = `${APP_NAME} — Agent 安全工作台`;

class RouteErrorBoundary extends Component<
  { resetKey: string; children: ReactNode },
  { error: Error | null; componentStack: string }
> {
  state: { error: Error | null; componentStack: string } = { error: null, componentStack: "" };

  static getDerivedStateFromError(error: Error): { error: Error; componentStack: string } {
    return { error, componentStack: "" };
  }

  componentDidCatch(error: Error, info: ErrorInfo): void {
    const fields = errorLogFields(error, info);
    console.error("muteki.route.error", {
      name: fields.name,
      message: fields.message,
      stack: fields.stack,
      componentStack: fields.componentStack,
    });
    this.setState({ componentStack: fields.componentStack });
  }

  componentDidUpdate(prevProps: { resetKey: string }): void {
    if (prevProps.resetKey !== this.props.resetKey && this.state.error) {
      this.setState({ error: null, componentStack: "" });
    }
  }

  render() {
    if (this.state.error) {
      return (
        <WorkspaceError
          error={this.state.error}
          componentStack={this.state.componentStack}
          reset={() => this.setState({ error: null, componentStack: "" })}
        />
      );
    }
    return this.props.children;
  }
}

function normalizePath(pathname: string): string {
  if (!pathname || pathname === "/") return "/";
  return pathname.endsWith("/") ? pathname.slice(0, -1) || "/" : pathname;
}

function withQuery(target: string, search: string): string {
  return search ? `${target}?${search}` : target;
}

type MatchResult = {
  title: string;
  noReferrer?: boolean;
  params: Record<string, string | string[]>;
  element: ReactNode;
};

function matchRoute(pathname: string, search: string): MatchResult {
  const path = normalizePath(pathname);
  const parts = path === "/" ? [] : path.slice(1).split("/");

  if (path === "/") {
    return { title: DEFAULT_TITLE, params: {}, element: <HomePage /> };
  }
  if (path === "/task" || path === "/solve") {
    return {
      title: DEFAULT_TITLE,
      params: {},
      element: <ClientRedirect to={withQuery("/ctf", search)} />,
    };
  }
  if (path === "/task/workers") {
    return {
      title: DEFAULT_TITLE,
      params: {},
      element: <ClientRedirect to={withQuery("/ctf/workers", search)} />,
    };
  }
  if (path === "/chat" || (parts.length === 2 && parts[0] === "chat")) {
    return { title: DEFAULT_TITLE, params: {}, element: null };
  }
  if (
    path === "/src" ||
    (parts[0] === "src" && parts[1] === "tasks" && parts.length >= 3)
  ) {
    return { title: DEFAULT_TITLE, params: {}, element: null };
  }
  if (path === "/ctf") {
    return { title: DEFAULT_TITLE, params: {}, element: <RunWorkbench /> };
  }
  if (path === "/ctf/reports") {
    return {
      title: `CTF Writeup · ${APP_NAME}`,
      params: {},
      element: <CtfReportsWorkbench />,
    };
  }
  if (path === "/ctf/workers") {
    return {
      title: `CTF Worker 设置 · ${APP_NAME}`,
      params: {},
      element: <CtfWorkerSettingsPage />,
    };
  }
  if (path === "/pentest") {
    return { title: DEFAULT_TITLE, params: {}, element: <PentestWorkbench /> };
  }
  if (path === "/pentest/reports") {
    return {
      title: `测试报告与漏洞中心 · ${APP_NAME}`,
      params: {},
      element: <PentestReportsWorkbench />,
    };
  }
  if (path === "/pentest/workers") {
    return {
      title: `Pentest Worker 设置 · ${APP_NAME}`,
      params: {},
      element: <PentestWorkerSettingsPage />,
    };
  }
  if (parts[0] === "run" && parts.length === 2 && parts[1]) {
    return {
      title: DEFAULT_TITLE,
      params: { id: parts[1] },
      element: <RunWorkbench />,
    };
  }
  if (
    parts[0] === "run" &&
    parts.length === 3 &&
    parts[1] &&
    parts[2] === "collaboration"
  ) {
    return {
      title: DEFAULT_TITLE,
      params: { id: parts[1] },
      element: <CollaborationPage />,
    };
  }
  if (
    parts[0] === "run" &&
    parts.length === 4 &&
    parts[1] &&
    parts[2] === "side" &&
    parts[3]
  ) {
    return {
      title: DEFAULT_TITLE,
      params: { id: parts[1], thread: parts[3] },
      element: <RunSideChatPage />,
    };
  }
  if (path === "/competitions") {
    return {
      title: DEFAULT_TITLE,
      params: {},
      element: <CompetitionCenterPage />,
    };
  }
  if (parts[0] === "competitions" && parts.length === 2 && parts[1]) {
    return {
      title: DEFAULT_TITLE,
      params: { id: parts[1] },
      element: <CompetitionPage />,
    };
  }
  if (path === "/settings") {
    return {
      title: DEFAULT_TITLE,
      params: {},
      element: <ClientRedirect to={withQuery(`/settings/${DEFAULT_SETTINGS_PAGE}`, search)} />,
    };
  }
  if (parts[0] === "settings" && parts.length === 2 && parts[1]) {
    return {
      title: DEFAULT_TITLE,
      params: { page: parts[1] },
      element: (
        <SettingsLayout>
          <SettingsPageRoute />
        </SettingsLayout>
      ),
    };
  }
  if (parts[0] === "share" && parts.length === 2 && parts[1]) {
    return {
      title: `只读会话分享 · ${APP_NAME}`,
      noReferrer: true,
      params: { id: parts[1] },
      element: <SharedConversationPage />,
    };
  }
  if (path === "/usage") {
    return { title: DEFAULT_TITLE, params: {}, element: <UsagePage /> };
  }
  if (path === "/native-report-preview") {
    return {
      title: DEFAULT_TITLE,
      params: {},
      element: <NativeReportPreviewPage />,
    };
  }
  if (path === "/studio-prototype") {
    return {
      title: DEFAULT_TITLE,
      params: {},
      element: <StudioPrototypeLayout>{null}</StudioPrototypeLayout>,
    };
  }
  if (path === "/studio-prototype/workspace") {
    return {
      title: DEFAULT_TITLE,
      params: {},
      element: (
        <StudioPrototypeLayout>
          <ClientRedirect to="/studio-prototype/workspace/library" />
        </StudioPrototypeLayout>
      ),
    };
  }
  if (
    path === "/studio-prototype/workspace/clues" ||
    path === "/studio-prototype/workspace/tasks" ||
    path === "/studio-prototype/workspace/library"
  ) {
    return {
      title: DEFAULT_TITLE,
      params: {},
      element: <StudioPrototypeLayout>{null}</StudioPrototypeLayout>,
    };
  }
  if (
    parts.length === 4 &&
    parts[0] === "studio-prototype" &&
    parts[1] === "workspace" &&
    parts[2] === "library" &&
    parts[3]
  ) {
    return {
      title: DEFAULT_TITLE,
      params: { sourceId: parts[3] },
      element: <StudioPrototypeLayout>{null}</StudioPrototypeLayout>,
    };
  }
  if (parts[0] === "studio-prototype" && parts.length === 2 && parts[1]) {
    return {
      title: DEFAULT_TITLE,
      params: { id: parts[1] },
      element: <StudioPrototypeLayout>{null}</StudioPrototypeLayout>,
    };
  }
  if (path === "/dev/ui") {
    return {
      title: `Muteki UI 内部预览 · ${APP_NAME}`,
      params: {},
      element: <DevUiPage />,
    };
  }
  if (path === "/dev/run-trace") {
    return {
      title: `活动时间线实验室 · ${APP_NAME}`,
      params: {},
      element: <DevRunTracePage />,
    };
  }
  if (path === "/dev/chat-motion") {
    return {
      title: `动效实验室 · ${APP_NAME}`,
      params: {},
      element: <DevChatMotionPage />,
    };
  }
  if (path === "/dev/bot") {
    return {
      title: `AgentBot 实验室 · ${APP_NAME}`,
      params: {},
      element: <DevBotPage />,
    };
  }
  return { title: DEFAULT_TITLE, params: {}, element: <NotFound /> };
}

export function AppRouter() {
  const pathname = usePathname();
  const search = useSearchParams().toString();
  const matched = useMemo(() => matchRoute(pathname, search), [pathname, search]);

  useEffect(() => {
    document.title = matched.title;
  }, [matched.title]);

  useEffect(() => {
    if (!matched.noReferrer) return;
    const meta = document.createElement("meta");
    meta.name = "referrer";
    meta.content = "no-referrer";
    document.head.appendChild(meta);
    return () => {
      meta.remove();
    };
  }, [matched.noReferrer]);

  return (
    <RouteErrorBoundary resetKey={`${pathname}?${search}`}>
      <RouteParamsContext.Provider value={matched.params}>
        <Suspense fallback={<div className="h-full w-full bg-cx-bg" aria-busy="true" />}>{matched.element}</Suspense>
      </RouteParamsContext.Provider>
    </RouteErrorBoundary>
  );
}
