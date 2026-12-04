import type { IconName } from "@muteki/ui";
import type { ToolItem } from "@muteki/ui/agent";
import type { ToolFile } from "@/lib/resourcePreview";
import { describeCommand, stripCommandWrapper } from "./commandDescription";

export { describeCommand, type CommandDescription, type CommandIntent } from "./commandDescription";

export type ToolKind =
  | "command"
  | "read"
  | "edit"
  | "search"
  | "list"
  | "browser"
  | "think"
  | "mcp"
  | "agent"
  | "other";

export interface ToolCommandAction {
  type: string;
  command?: string;
  name?: string;
  path?: string | null;
  query?: string | null;
}

export type PresentableTool = ToolItem & {
  isAgent?: boolean;
  commandActions?: ToolCommandAction[];
  mcpServer?: string;
  resources?: ToolFile[];
};

export interface ToolEditStat {
  additions: number;
  deletions: number;
  paths: string[];
}

const COMMAND_MARKERS = ["terminal", "shell", "bash", "exec", "command", "run_terminal", "cmd", "powershell"];
const EDIT_MARKERS = ["edit", "write", "patch", "str_replace", "create_file", "apply", "notebook", "replace", "file_change"];
const READ_MARKERS = ["read", "view", "open_file", "get_file", "cat", "fetch_file"];
const SEARCH_MARKERS = ["search", "grep", "find", "glob", "ripgrep"];
const LIST_MARKERS = ["list", "ls", "directory", "tree"];
const BROWSER_MARKERS = ["browser", "playwright", "chrome", "webfetch", "web_fetch", "websearch", "web_search", "navigate", "screenshot"];

function hasMarker(name: string, markers: string[]): boolean {
  return markers.some((marker) => name.includes(marker));
}

const ICON_HINT: Record<string, ToolKind> = {
  run: "command",
  write: "edit",
  read: "read",
  search: "search",
  think: "think",
};

export function unqualifiedToolName(name: string): string {
  const normalized = name.toLowerCase();
  return normalized.split(/__+|[./:]/).at(-1) || normalized;
}

export function toolKind(tool: PresentableTool): ToolKind {
  switch (tool.kind) {
    case "read": return "read";
    case "edit": case "delete": case "move": case "file_change": return "edit";
    case "execute": case "command": return "command";
    case "search": return "search";
    case "fetch": case "web": return "browser";
    case "think": return "think";
    case "mcp": return "mcp";
    case "agent": return "agent";
  }
  if (unqualifiedToolName(tool.name).startsWith("muteki_")) return "mcp";
  if (tool.mcpServer) return "mcp";
  const hinted = tool.icon ? ICON_HINT[tool.icon] : undefined;
  if (hinted) return hinted;
  const name = tool.name.toLowerCase();
  if (tool.isAgent === true || (tool.isAgent == null
      && ["task", "agent", "subagent", "spawn_agent", "run_subagent"].includes(name))) {
    return "agent";
  }
  if (name.startsWith("mcp") || name.includes("mcp__") || name.startsWith("muteki_") || name.includes(".muteki_")) {
    return "mcp";
  }
  if (hasMarker(name, BROWSER_MARKERS) || name.startsWith("web")) return "browser";
  if (name.includes("think") || name.includes("reason")) return "think";
  if (hasMarker(name, COMMAND_MARKERS)) return "command";
  if (hasMarker(name, EDIT_MARKERS)) return "edit";
  if (hasMarker(name, SEARCH_MARKERS)) return "search";
  if (hasMarker(name, READ_MARKERS)) return "read";
  if (hasMarker(name, LIST_MARKERS)) return "list";
  return "other";
}

export function toolKindIcon(kind: ToolKind): IconName {
  switch (kind) {
    case "command":
      return "terminal";
    case "read":
      return "eye";
    case "edit":
      return "fileDiff";
    case "search":
      return "search";
    case "list":
      return "folderOpen";
    case "browser":
      return "globe";
    case "think":
      return "brain";
    case "mcp":
      return "plug";
    case "agent":
      return "bot";
    case "other":
      return "wrench";
    default: {
      const exhaustive: never = kind;
      return exhaustive;
    }
  }
}

export function parseToolArgs(value: string | undefined): Record<string, unknown> {
  const text = String(value || "").trim();
  if (!text) return {};
  try {
    const parsed = JSON.parse(text) as unknown;
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) return parsed as Record<string, unknown>;
    if (typeof parsed === "string") return { command: parsed };
    if (Array.isArray(parsed)) return { command: parsed.map(String).join(" ") };
    return {};
  } catch {
    return { command: text };
  }
}

function str(value: unknown): string {
  if (value == null) return "";
  if (typeof value === "string") return value;
  if (Array.isArray(value)) return value.map((item) => str(item)).filter(Boolean).join(" ");
  if (typeof value === "number" || typeof value === "boolean") return String(value);
  return "";
}

function firstOf(args: Record<string, unknown>, keys: string[]): string {
  for (const key of keys) {
    const value = str(args[key]).trim();
    if (value) return value;
  }
  return "";
}

const PATH_KEYS = ["path", "Path", "file_path", "filePath", "filename", "file", "target_file", "notebook_path", "uri"];

function prettyMcpName(name: string): string {
  const parts = name.split("__").filter(Boolean);
  if (parts.length >= 3 && parts[0].toLowerCase() === "mcp") return `${parts[1]} · ${parts.slice(2).join("_")}`;
  return name;
}

export function toolLabel(tool: PresentableTool, kind = toolKind(tool)): string {
  const name = tool.name.toLowerCase();
  switch (kind) {
    case "command":
      return "运行";
    case "read":
      return "读取";
    case "edit":
      return name.includes("create") || (name.includes("write") && !name.includes("edit")) ? "写入" : "编辑";
    case "search":
      return "搜索";
    case "list":
      return "列出";
    case "browser":
      return name.includes("search") ? "网页搜索" : "浏览";
    case "think":
      return "思考";
    case "mcp":
      return prettyMcpName(tool.name);
    case "agent":
      return "委派线程";
    case "other":
      return tool.name;
    default: {
      const exhaustive: never = kind;
      return exhaustive;
    }
  }
}

function compact(value: string, max = 160): string {
  const single = value.replace(/\s+/g, " ").trim();
  return single.length > max ? `${single.slice(0, max - 1)}…` : single;
}

export function toolArgSummary(tool: PresentableTool, kind = toolKind(tool)): string {
  const args = parseToolArgs(tool.argsSummary);
  switch (kind) {
    case "command":
      return compact(stripCommandWrapper(firstOf(args, ["command", "cmd", "shell_command", "script", "input"])));
    case "read":
    case "edit":
    case "list": {
      const path = firstOf(args, [...PATH_KEYS, "directory", "dir", "cwd"]);
      if (path) return compact(path);
      const changed = changeEntries(args).map((entry) => entry.path);
      if (changed.length) return compact(changed.join(", "));
      const patchPaths = patchFilePaths(firstOf(args, ["patch", "input", "diff"]));
      if (patchPaths.length) return compact(patchPaths.join(", "));
      break;
    }
    case "search": {
      const query = firstOf(args, ["query", "pattern", "regex", "search", "q", "glob_pattern", "glob"]);
      const scope = firstOf(args, ["path", "directory", "include"]);
      if (query) return compact(scope ? `${query}  ${scope}` : query);
      break;
    }
    case "browser": {
      const target = firstOf(args, ["url", "query", "search_term", "href"]);
      if (target) return compact(target);
      break;
    }
    case "agent": {
      const description = firstOf(args, ["description", "title", "prompt", "task"]);
      if (description) return compact(description);
      break;
    }
    case "think":
    case "mcp":
    case "other":
      break;
    default: {
      const exhaustive: never = kind;
      return exhaustive;
    }
  }
  if (tool.chip) return compact(tool.chip);
  const firstString = Object.values(args).map(str).find((value) => value.trim());
  if (firstString) return compact(firstString);
  return compact(tool.argsSummary || "");
}

function countLines(value: string): number {
  if (!value) return 0;
  return value.replace(/\n$/, "").split("\n").length;
}

interface ChangeEntry {
  path: string;
  kind: string;
  diff: string;
}

function changeEntries(args: Record<string, unknown>): ChangeEntry[] {
  const raw = args.changes;
  if (!Array.isArray(raw)) return [];
  const out: ChangeEntry[] = [];
  for (const item of raw) {
    if (!item || typeof item !== "object") continue;
    const row = item as Record<string, unknown>;
    const path = firstOf(row, ["path", "filename", "file"]);
    if (!path) continue;
    const kind = firstOf(row, ["kind", "status", "type", "change_type"]).toLowerCase();
    let diff = firstOf(row, ["diff", "patch", "unified_diff", "unifiedDiff", "content"]);
    if (diff && !/^[+\- @]/m.test(diff)) {
      const sign = kind === "delete" ? "-" : "+";
      diff = splitLines(diff).map((line) => `${sign}${line}`).join("\n");
    }
    out.push({ path, kind, diff });
  }
  return out;
}

function patchFilePaths(patch: string): string[] {
  if (!patch) return [];
  const paths = new Set<string>();
  for (const match of patch.matchAll(/^\*\*\* (?:Update|Add|Delete) File: (.+)$/gm)) paths.add(match[1].trim());
  for (const match of patch.matchAll(/^\+\+\+ b\/(.+)$/gm)) paths.add(match[1].trim());
  return [...paths];
}

function patchStat(patch: string): { additions: number; deletions: number } | null {
  if (!patch || !/^[+-]/m.test(patch)) return null;
  let additions = 0;
  let deletions = 0;
  for (const line of patch.split("\n")) {
    if (line.startsWith("+++") || line.startsWith("---") || line.startsWith("***")) continue;
    if (line.startsWith("+")) additions += 1;
    else if (line.startsWith("-")) deletions += 1;
  }
  return additions || deletions ? { additions, deletions } : null;
}

export function toolEditStat(tool: PresentableTool, kind = toolKind(tool)): ToolEditStat | null {
  if (kind !== "edit") return null;
  const args = parseToolArgs(tool.argsSummary);
  const changes = changeEntries(args);
  if (changes.length) {
    let additions = 0;
    let deletions = 0;
    for (const entry of changes) {
      const stat = patchStat(entry.diff);
      additions += stat?.additions ?? 0;
      deletions += stat?.deletions ?? 0;
    }
    return { additions, deletions, paths: changes.map((entry) => entry.path) };
  }
  const path = firstOf(args, PATH_KEYS);
  const patch = firstOf(args, ["patch", "diff", "input", "command"]);
  const fromPatch = patchStat(patch);
  if (fromPatch) {
    const paths = patchFilePaths(patch);
    return { ...fromPatch, paths: paths.length ? paths : path ? [path] : [] };
  }
  const oldText = str(args.old_string ?? args.oldString ?? args.old_str);
  const newText = str(args.new_string ?? args.newString ?? args.new_str);
  if (oldText || newText) {
    return { additions: countLines(newText), deletions: countLines(oldText), paths: path ? [path] : [] };
  }
  if (Array.isArray(args.edits)) {
    let additions = 0;
    let deletions = 0;
    for (const edit of args.edits) {
      if (!edit || typeof edit !== "object") continue;
      const row = edit as Record<string, unknown>;
      additions += countLines(str(row.new_string ?? row.newString));
      deletions += countLines(str(row.old_string ?? row.oldString));
    }
    return { additions, deletions, paths: path ? [path] : [] };
  }
  const content = str(args.content ?? args.contents ?? args.text ?? args.file_text);
  if (content) return { additions: countLines(content), deletions: 0, paths: path ? [path] : [] };
  return path ? { additions: 0, deletions: 0, paths: [path] } : null;
}

function readPath(tool: PresentableTool): string {
  return firstOf(parseToolArgs(tool.argsSummary), PATH_KEYS);
}

const SUMMARY_PHRASE: Record<Exclude<ToolKind, "think">, (count: number) => string> = {
  read: (n) => `读取 ${n} 个文件`,
  edit: (n) => `编辑 ${n} 个文件`,
  command: (n) => `运行 ${n} 条命令`,
  search: (n) => `搜索 ${n} 次`,
  list: (n) => `查看 ${n} 个目录`,
  browser: (n) => `访问网页 ${n} 次`,
  mcp: (n) => `调用 ${n} 次 MCP 工具`,
  agent: (n) => `委派 ${n} 个线程`,
  other: (n) => `使用 ${n} 次其他工具`,
};

export function summarizeTools(tools: PresentableTool[], maxPhrases = 3): string {
  return summarizeToolContributions(tools.map(toolSummaryContribution), maxPhrases);
}

export interface ToolSummaryContribution {
  kind: Exclude<ToolKind, "think">;
  paths: string[];
}

export function toolSummaryContribution(tool: PresentableTool): ToolSummaryContribution | null {
  const kind = toolKind(tool);
  if (kind === "think") return null;
  if (kind === "read") return { kind, paths: [readPath(tool)].filter(Boolean) };
  if (kind === "edit") return { kind, paths: toolEditStat(tool, kind)?.paths ?? [] };
  return { kind, paths: [] };
}

export function summarizeToolContributions(
  contributions: Iterable<ToolSummaryContribution | null>,
  maxPhrases = 3,
): string {
  const order: Exclude<ToolKind, "think">[] = [];
  const counts = new Map<Exclude<ToolKind, "think">, number>();
  const paths = new Map<"read" | "edit", Set<string>>([["read", new Set()], ["edit", new Set()]]);
  for (const contribution of contributions) {
    if (!contribution) continue;
    const { kind } = contribution;
    if (!counts.has(kind)) order.push(kind);
    if ((kind === "read" || kind === "edit") && contribution.paths.length) {
      const seen = paths.get(kind)!;
      const before = seen.size;
      contribution.paths.forEach((path) => seen.add(path));
      counts.set(kind, (counts.get(kind) ?? 0) + (seen.size - before));
      continue;
    }
    counts.set(kind, (counts.get(kind) ?? 0) + 1);
  }
  const phrases = order.filter((kind) => (counts.get(kind) ?? 0) > 0).map((kind) => SUMMARY_PHRASE[kind](counts.get(kind) ?? 0));
  if (phrases.length <= maxPhrases) return phrases.join("，");
  return `${phrases.slice(0, maxPhrases).join("，")}等`;
}

export interface ToolEditLine {
  id: string;
  type: "added" | "removed" | "context";
  oldLine?: number;
  newLine?: number;
  content: string;
}

const MAX_EDIT_LINES = 400;

function splitLines(value: string): string[] {
  return value ? value.replace(/\n$/, "").split("\n") : [];
}

export function linesFromPatch(patch: string): ToolEditLine[] {
  const out: ToolEditLine[] = [];
  let oldNo: number | undefined;
  let newNo: number | undefined;
  for (const raw of patch.split("\n")) {
    const hunk = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(raw);
    if (hunk) {
      oldNo = Number(hunk[1]);
      newNo = Number(hunk[2]);
      continue;
    }
    if (/^(\*\*\*|diff --git|index |--- |\+\+\+ |@@)/.test(raw)) continue;
    if (raw.startsWith("+")) {
      out.push({ id: String(out.length), type: "added", newLine: newNo, content: raw.slice(1) });
      if (newNo != null) newNo += 1;
    } else if (raw.startsWith("-")) {
      out.push({ id: String(out.length), type: "removed", oldLine: oldNo, content: raw.slice(1) });
      if (oldNo != null) oldNo += 1;
    } else if (raw.startsWith(" ")) {
      out.push({ id: String(out.length), type: "context", oldLine: oldNo, newLine: newNo, content: raw.slice(1) });
      if (oldNo != null) oldNo += 1;
      if (newNo != null) newNo += 1;
    }
  }
  return out;
}

function linesFromReplace(oldText: string, newText: string, start: number): ToolEditLine[] {
  return [
    ...splitLines(oldText).map((content, index) => ({ id: String(start + index), type: "removed" as const, content })),
    ...splitLines(newText).map((content, index) => ({ id: `${start}+${index}`, type: "added" as const, content })),
  ];
}

export function toolEditLines(tool: PresentableTool, kind = toolKind(tool)): ToolEditLine[] | null {
  if (kind !== "edit") return null;
  const args = parseToolArgs(tool.argsSummary);
  let lines: ToolEditLine[] = [];
  const changes = changeEntries(args);
  const patch = firstOf(args, ["patch", "diff", "input", "command"]);
  if (changes.length) {
    lines = changes.flatMap((entry, index) =>
      linesFromPatch(entry.diff).map((line) => ({ ...line, id: `${index}:${line.id}` })),
    );
  } else if (patchStat(patch)) {
    lines = linesFromPatch(patch);
  } else if (args.old_string != null || args.new_string != null || args.oldString != null || args.newString != null || args.old_str != null || args.new_str != null) {
    lines = linesFromReplace(
      str(args.old_string ?? args.oldString ?? args.old_str),
      str(args.new_string ?? args.newString ?? args.new_str),
      0,
    );
  } else if (Array.isArray(args.edits)) {
    for (const edit of args.edits) {
      if (!edit || typeof edit !== "object") continue;
      const row = edit as Record<string, unknown>;
      lines.push(...linesFromReplace(str(row.old_string ?? row.oldString), str(row.new_string ?? row.newString), lines.length));
    }
  } else {
    const content = str(args.content ?? args.contents ?? args.text ?? args.file_text);
    lines = splitLines(content).map((line, index) => ({ id: String(index), type: "added", newLine: index + 1, content: line }));
  }
  if (!lines.length) return null;
  return lines.length > MAX_EDIT_LINES ? lines.slice(0, MAX_EDIT_LINES) : lines;
}

export function formatToolDuration(ms?: number): string {
  if (ms == null || !Number.isFinite(ms) || ms <= 0) return "";
  if (ms < 1000) return `${Math.round(ms)}ms`;
  const seconds = ms / 1000;
  if (seconds < 60) return `${seconds.toFixed(seconds < 10 ? 1 : 0)}s`;
  const minutes = Math.floor(seconds / 60);
  return `${minutes}m ${Math.round(seconds % 60)}s`;
}

export function formatTurnDuration(ms: number): string {
  if (ms > 0 && ms < 1000) return "<1 秒";
  const totalSeconds = Math.max(0, Math.round(ms / 1000));
  if (totalSeconds < 60) return `${totalSeconds} 秒`;
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  if (hours > 0) return `${hours} 小时${minutes ? ` ${minutes} 分` : ""}`;
  return `${minutes} 分${seconds ? ` ${seconds} 秒` : ""}`;
}

export function formatElapsedClock(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  const pad = (value: number) => String(value).padStart(2, "0");
  return hours ? `${hours}:${pad(minutes)}:${pad(seconds)}` : `${minutes}:${pad(seconds)}`;
}

export type ToolActivityCategory = "tool" | "edit" | "explore" | "command" | "web" | "browse";

export interface ToolActivityPart {
  text: string;
  tone?: "verb" | "mono" | "muted";
}

export interface ToolActivityRow {
  key: string;
  category: ToolActivityCategory;
  parts: ToolActivityPart[];
  title?: string;
  body?: "output" | "diff" | "image";
  additions?: number;
  deletions?: number;
  command?: string;
  targets?: string[];
  mergeKey?: string;
  count?: number;
}

const MUTEKI_ACTIVITY: Record<string, [string, string]> = {
  muteki_list_projects: ["查询", "Muteki 项目"],
  muteki_list_tasks: ["查询", "单题任务"],
  muteki_get_task: ["读取", "单题任务"],
  muteki_list_runs: ["查询", "Run 列表"],
  muteki_get_command_receipt: ["核对", "控制命令结果"],
  muteki_create_task: ["创建", "单题任务"],
  muteki_dispatch_challenge: ["下发", "CTF 单题任务"],
  muteki_create_run: ["创建", "Run"],
  muteki_start_swarm: ["启动", "Coordinator"],
  muteki_resolve_run: ["汇总", "Run 结果"],
  muteki_get_run_snapshot: ["读取", "Run 快照"],
  muteki_read_run_events: ["读取", "Run 事件"],
  muteki_wait_run: ["等待", "Run 进展"],
  muteki_read_shared_graph: ["读取", "Run 共享图"],
  muteki_pause_run: ["暂停", "Run"],
  muteki_resume_run: ["恢复", "Run"],
  muteki_stop_run: ["停止", "Run"],
  muteki_send_operator_directive: ["发送", "Operator 指令"],
  muteki_add_run_context: ["注入", "Run 上下文"],
  muteki_spawn_run_worker: ["增加", "Worker"],
  muteki_cancel_run_worker: ["取消", "Worker"],
  muteki_list_threads: ["列出", "线程"],
  muteki_outline: ["概览", "线程"],
  muteki_read: ["读取", "线程"],
  muteki_get_thread: ["查看", "线程"],
  muteki_search: ["搜索", "内容"],
  muteki_search_in_item: ["搜索", "条目内容"],
  muteki_send_message: ["发送", "消息"],
  muteki_start_thread: ["新建", "线程"],
  muteki_update_threads: ["更新", "线程"],
  muteki_move_thread: ["移动", "线程"],
  muteki_delete_threads: ["删除", "线程"],
  muteki_notify_when: ["设置", "提醒"],
  muteki_cancel_notify: ["取消", "提醒"],
  muteki_settle_self: ["安排", "收尾本线程"],
  muteki_request_grant: ["申请", "权限"],
  muteki_respond_approval: ["答复", "审批"],
  muteki_respond_input: ["回答", "输入"],
  muteki_report_result: ["汇报", "结果"],
  muteki_record_review: ["记录", "审查"],
  muteki_review_candidates: ["读取", "审查候选"],
  muteki_control_thread: ["控制", "线程"],
  muteki_get_settings: ["读取", "设置"],
  muteki_patch_settings: ["修改", "设置"],
  muteki_get_git: ["读取", "Git 状态"],
  muteki_git: ["执行", "Git 操作"],
  muteki_get_pull_request: ["读取", "拉取请求"],
  muteki_pull_request: ["操作", "拉取请求"],
  muteki_file_history: ["读取", "文件历史"],
  muteki_rewind: ["回退", "对话"],
  muteki_reference: ["引用", "线程"],
  muteki_terminal: ["操作", "终端"],
  muteki_read_terminal: ["读取", "终端"],
  muteki_create_project: ["创建", "项目"],
  muteki_list_providers: ["列出", "模型服务"],
  muteki_pentest_deep_dive: ["启动", "Pentest 深挖"],
  muteki_http_send: ["发送", "HTTP 探测"],
  muteki_identity_diff: ["对比", "多身份越权"],
  muteki_mutator_save: ["保存", "请求签名器"],
  muteki_src_graph_commit: ["写入", "SRC 研究图"],
  muteki_src_graph_query: ["查询", "SRC 研究图"],
};

const EXPLORE_ACTIONS = new Set(["read", "listFiles", "search"]);

function pathBase(path: string): string {
  const normalized = path.replace(/\\/g, "/").replace(/\/+$/, "");
  return normalized.split("/").filter(Boolean).at(-1) || path;
}

function verbPart(active: boolean, verb: string): ToolActivityPart {
  return { text: active ? `正在${verb}` : verb, tone: "verb" };
}

function exploreRow(key: string, action: ToolCommandAction, active: boolean): ToolActivityRow {
  const path = String(action.path || "").trim();
  const query = String(action.query || "").trim();
  const title = path || action.command || undefined;
  if (action.type === "read") {
    const name = String(action.name || "").trim() || (path ? pathBase(path) : "");
    return {
      key, category: "explore", title,
      targets: [path || name || key],
      mergeKey: path ? `read:${path}` : undefined,
      parts: name ? [verbPart(active, "读取"), { text: " " }, { text: name, tone: "mono" }] : [verbPart(active, "读取"), { text: "文件" }],
    };
  }
  if (action.type === "listFiles") {
    return {
      key, category: "explore", title,
      targets: [path || "."],
      parts: path
        ? [verbPart(active, "列出"), { text: " " }, { text: compact(path, 80), tone: "mono" }]
        : [verbPart(active, "列出"), { text: "文件" }],
    };
  }
  const searchParts: ToolActivityPart[] = query
    ? [verbPart(active, "搜索"), { text: " " }, { text: compact(query, 80), tone: "mono" }, ...(path ? [{ text: ` · ${compact(path, 80)}`, tone: "muted" as const }] : [])]
    : [verbPart(active, "搜索"), { text: "文件" }];
  return { key, category: "explore", title, targets: [path || `query:${query || key}`], parts: searchParts };
}

function commandRow(tool: PresentableTool, full: string, active: boolean): ToolActivityRow {
  const info = describeCommand(full);
  const note = toolTimedOut(tool) ? "超时" : tool.status === "declined" ? "未执行" : tool.status === "cancelled" ? "已停止" : "";
  const parts: ToolActivityPart[] = [
    verbPart(active, info.verb),
    { text: " " },
    { text: info.target, tone: "mono" },
    ...(info.detail ? [{ text: ` · ${info.detail}`, tone: "muted" as const }] : []),
    ...(note && tool.status !== "failed" ? [{ text: ` · ${note}`, tone: "muted" as const }] : []),
  ];
  const single = info.intent === "read" && info.paths.length === 1 ? info.paths[0] : "";
  return {
    key: tool.id,
    category: info.explore ? "explore" : "command",
    body: "output",
    title: full,
    command: full,
    targets: info.explore ? [info.paths.join(",") || `query:${info.target}`] : undefined,
    mergeKey: single ? `read:${single}` : undefined,
    parts,
  };
}

function editVerb(tool: PresentableTool, args: Record<string, unknown>): string {
  const kinds = new Set(changeEntries(args).map((entry) => entry.kind));
  if (kinds.size === 1) {
    if (kinds.has("add") || kinds.has("create") || kinds.has("added")) return "创建";
    if (kinds.has("delete") || kinds.has("deleted") || kinds.has("remove")) return "删除";
  }
  const name = tool.name.toLowerCase();
  return name.includes("create") || (name.includes("write") && !name.includes("edit")) ? "创建" : "编辑";
}

function normalizeImageSrc(raw: unknown): string | null {
  if (!raw) return null;
  if (typeof raw === "string") {
    const trimmed = raw.trim();
    if (!trimmed) return null;
    if (trimmed.startsWith("data:") || trimmed.startsWith("http://") || trimmed.startsWith("https://") || trimmed.startsWith("/")) {
      return trimmed;
    }
    if (/^[A-Za-z0-9+/=\s]{64,}$/.test(trimmed)) {
      return `data:image/png;base64,${trimmed.replace(/\s+/g, "")}`;
    }
    return null;
  }
  if (typeof raw === "object") {
    const record = raw as Record<string, unknown>;
    if (typeof record.url === "string" && record.url) return record.url;
    if (typeof record.src === "string" && record.src) return record.src;
    const data = typeof record.data === "string" ? record.data
      : typeof record.base64 === "string" ? record.base64
        : null;
    if (data) {
      if (data.startsWith("data:")) return data;
      const mime = typeof record.mime === "string" ? record.mime
        : typeof record.mime_type === "string" ? record.mime_type
          : typeof record.media_type === "string" ? record.media_type
            : "image/png";
      return `data:${mime};base64,${data}`;
    }
  }
  return null;
}

export function toolImages(tool: PresentableTool): Array<{ src: string; alt?: string }> {
  if (tool.resources?.length) return [];
  const images: Array<{ src: string; alt?: string }> = [];
  const seen = new Set<string>();
  const push = (raw: unknown, alt?: string) => {
    const src = normalizeImageSrc(raw);
    if (!src || seen.has(src)) return;
    seen.add(src);
    images.push({ src, alt });
  };
  const args = parseToolArgs(tool.argsSummary);
  const path = firstOf(args, PATH_KEYS);
  if (args) {
    push(args.image, path || "图片预览");
    push(args.screenshot, "截图预览");
    if (Array.isArray(args.images)) {
      for (const item of args.images) push(item, path || "图片预览");
    }
  }
  const extra = tool as unknown as Record<string, unknown>;
  if (Array.isArray(extra.imageReads)) {
    for (const item of extra.imageReads) push(item, path || "图片预览");
  }
  if (Array.isArray(extra.image_reads)) {
    for (const item of extra.image_reads) push(item, path || "图片预览");
  }
  const out = parseToolArgs(tool.outputSummary);
  if (out) {
    push(out.screenshot, "截图预览");
    push(out.image, path || "图片预览");
    if (typeof out.data === "string" && (typeof out.mime === "string" || typeof out.mime_type === "string")) {
      push(out, path || "截图预览");
    }
  }
  return images;
}

export function toolActivityRows(tool: PresentableTool): ToolActivityRow[] {
  const kind = toolKind(tool);
  const active = tool.status === "running" || tool.status === "pending";
  const args = parseToolArgs(tool.argsSummary);
  const images = toolImages(tool);
  if (tool.name === "image_read") {
    const path = firstOf(args, PATH_KEYS);
    return [{
      key: tool.id,
      category: "explore",
      title: path || undefined,
      body: images.length > 0 ? "image" : undefined,
      parts: path
        ? [verbPart(active, "查看图片"), { text: " " }, { text: pathBase(path), tone: "mono" }]
        : [verbPart(active, "查看图片")],
    }];
  }
  const rows = ((): ToolActivityRow[] => {
  switch (kind) {
    case "command": {
      const actions = (tool.commandActions || []).filter((action) => action && typeof action.type === "string");
      if (actions.length && actions.every((action) => EXPLORE_ACTIONS.has(action.type))) {
        return actions.map((action, index) => exploreRow(`${tool.id}:${index}`, action, active));
      }
      const full = stripCommandWrapper(firstOf(args, ["command", "cmd", "shell_command", "script", "input"]));
      if (full) return [commandRow(tool, full, active)];
      return [{ key: tool.id, category: "command", body: "output", parts: [verbPart(active, "运行命令")] }];
    }
    case "read":
      return [exploreRow(tool.id, { type: "read", path: firstOf(args, PATH_KEYS) }, active)];
    case "list":
      return [exploreRow(tool.id, { type: "listFiles", path: firstOf(args, [...PATH_KEYS, "directory", "dir", "cwd"]) }, active)];
    case "search":
      return [exploreRow(tool.id, {
        type: "search",
        query: firstOf(args, ["query", "pattern", "regex", "search", "q", "glob_pattern", "glob"]),
        path: firstOf(args, ["path", "directory"]),
      }, active)];
    case "edit": {
      const stat = toolEditStat(tool, kind);
      const paths = stat?.paths ?? [];
      const target = paths.length === 1 ? pathBase(paths[0]) : paths.length ? `${paths.length} 个文件` : "文件";
      return [{
        key: tool.id, category: "edit", title: paths.join("\n") || undefined, targets: paths.length ? paths : undefined,
        body: toolEditLines(tool, kind) ? "diff" : undefined,
        additions: stat?.additions, deletions: stat?.deletions,
        parts: [verbPart(active, editVerb(tool, args)), { text: " " }, { text: target, tone: paths.length === 1 ? "mono" : undefined }],
      }];
    }
    case "browser": {
      if (isWebSearchTool(tool, kind)) {
        const query = firstOf(args, ["query", "search_term", "q"]);
        return [{
          key: tool.id, category: "web",
          parts: [verbPart(active, "搜索网页"), ...(query ? [{ text: `：${compact(query, 80)}` }] : [])],
        }];
      }
      const url = firstOf(args, ["url", "href", "uri"]);
      const pattern = firstOf(args, ["pattern"]);
      if (pattern && tool.name.toLowerCase().includes("find_in_page")) {
        return [{
          key: tool.id, category: "browse", title: url || undefined,
          parts: [verbPart(active, "页面内查找"), { text: ` “${compact(pattern, 60)}”` }],
        }];
      }
      return [{
        key: tool.id, category: "browse", title: url || undefined,
        parts: url ? [verbPart(active, "浏览"), { text: " " }, { text: compact(readableUrl(url), 80), tone: "mono" }] : [verbPart(active, "浏览"), { text: "网页" }],
      }];
    }
    case "mcp": {
      const unqualified = unqualifiedToolName(tool.name);
      const muteki = MUTEKI_ACTIVITY[unqualified];
      if (muteki) return [{ key: tool.id, category: "tool", parts: [verbPart(active, muteki[0]), { text: ` ${muteki[1]}` }] }];
      const label = tool.mcpServer && !tool.name.includes("__") ? `${tool.mcpServer} · ${tool.name}` : prettyMcpName(tool.name);
      return [{ key: tool.id, category: "tool", parts: [verbPart(active, "调用"), { text: " " }, { text: label, tone: "mono" }] }];
    }
    case "agent": {
      const description = toolArgSummary(tool, kind);
      return [{ key: tool.id, category: "tool", parts: [verbPart(active, "委派"), { text: "线程" }, ...(description ? [{ text: `：${description}` }] : [])] }];
    }
    case "think":
      return [{ key: tool.id, category: "tool", parts: [verbPart(active, "思考")] }];
    case "other":
      return [{ key: tool.id, category: "tool", parts: [verbPart(active, "调用"), { text: " " }, { text: tool.name, tone: "mono" }] }];
    default: {
      const exhaustive: never = kind;
      return exhaustive;
    }
  }
  })();
  if (images.length === 0) return rows;
  return rows.map((row) => (row.body ? row : { ...row, body: "image" as const }));
}

export function isWebSearchTool(tool: PresentableTool, kind = toolKind(tool)): boolean {
  return kind === "browser" && tool.name.toLowerCase().includes("search");
}

const PAGE_READ_MARKERS = ["fetch", "open_page", "open_url", "read_url", "read_page", "find_in_page"];

export function isWebResearchTool(tool: PresentableTool, kind = toolKind(tool)): boolean {
  return isWebSearchTool(tool, kind) || (kind === "browser" && hasMarker(tool.name.toLowerCase(), PAGE_READ_MARKERS));
}

function readableUrl(url: string): string {
  try {
    const parsed = new URL(url);
    const path = parsed.pathname.replace(/\/+$/, "");
    return `${parsed.hostname.replace(/^www\./, "")}${path}`;
  } catch {
    return url;
  }
}

export interface WebSource {
  url: string;
  title?: string;
}

const RESULT_LIST_KEYS = ["results", "sources", "items", "organic", "web", "links", "urls"];
const URL_PATTERN = /https?:\/\/[^\s"'<>()\]]+/g;

function webSourceOf(value: unknown): WebSource | null {
  if (typeof value === "string") return /^https?:\/\//.test(value) ? { url: value } : null;
  if (!value || typeof value !== "object") return null;
  const row = value as Record<string, unknown>;
  const url = firstOf(row, ["url", "link", "href", "uri"]);
  if (!/^https?:\/\//.test(url)) return null;
  const title = firstOf(row, ["title", "name", "site_name"]);
  return title ? { url, title } : { url };
}

export function toolWebSources(tool: PresentableTool): WebSource[] {
  const raw = String(tool.outputSummary || "").trim();
  if (!raw) return [];
  let list: unknown[] | null = null;
  if (raw.startsWith("{") || raw.startsWith("[")) {
    try {
      const parsed = JSON.parse(raw) as unknown;
      if (Array.isArray(parsed)) list = parsed;
      else if (parsed && typeof parsed === "object") {
        const row = parsed as Record<string, unknown>;
        const key = RESULT_LIST_KEYS.find((name) => Array.isArray(row[name]));
        if (key) list = row[key] as unknown[];
      }
    } catch {
      list = null;
    }
  }
  const candidates = list ? list.map(webSourceOf) : [...raw.matchAll(URL_PATTERN)].map((match) => ({ url: match[0].replace(/[.,;:]+$/, "") }));
  const seen = new Set<string>();
  const out: WebSource[] = [];
  for (const source of candidates) {
    if (!source || seen.has(source.url)) continue;
    seen.add(source.url);
    out.push(source);
  }
  return out;
}

export function toolActivityText(row: ToolActivityRow): string {
  return row.parts.map((part) => part.text).join("");
}

export interface ActivityCounts {
  explore: number;
  command: number;
  edit: number;
  tool: number;
  web: number;
  browse: number;
}

export function countActivity(rows: readonly ToolActivityRow[]): ActivityCounts {
  const seen: Record<ToolActivityCategory, Set<string>> = {
    explore: new Set(), command: new Set(), edit: new Set(), tool: new Set(), web: new Set(), browse: new Set(),
  };
  for (const row of rows) {
    for (const target of row.targets?.length ? row.targets : [row.key]) seen[row.category].add(target);
  }
  return {
    explore: seen.explore.size,
    command: seen.command.size,
    edit: seen.edit.size,
    tool: seen.tool.size,
    web: seen.web.size,
    browse: seen.browse.size,
  };
}

const ACTIVITY_PHRASE: Record<ToolActivityCategory, (count: number) => string> = {
  explore: (n) => `探索 ${n} 个文件`,
  command: (n) => `运行 ${n} 条命令`,
  edit: (n) => `编辑 ${n} 个文件`,
  tool: (n) => `调用 ${n} 个工具`,
  web: (n) => `搜索 ${n} 次网页`,
  browse: (n) => `浏览 ${n} 个网页`,
};

export function summarizeToolActivity(rows: readonly ToolActivityRow[], live = false): string {
  const counts = countActivity(rows);
  const order: ToolActivityCategory[] = [];
  for (const row of rows) if (!order.includes(row.category)) order.push(row.category);
  const phrases = order.filter((category) => counts[category] > 0).map((category) => ACTIVITY_PHRASE[category](counts[category]));
  if (!phrases.length) return "";
  phrases[0] = `${live ? "正在" : "已"}${phrases[0]}`;
  return phrases.join("，");
}

export function countFailedTools(tools: readonly PresentableTool[]): number {
  return new Set(tools.filter((tool) => tool.status === "failed").map((tool) => tool.id)).size;
}

export function mergeRepeatedReads<T extends { row: ToolActivityRow; tool: PresentableTool }>(
  entries: readonly T[],
): Array<T & { tools: PresentableTool[] }> {
  const out: Array<T & { tools: PresentableTool[] }> = [];
  const byKey = new Map<string, number>();
  for (const entry of entries) {
    const key = entry.row.mergeKey;
    const at = key ? byKey.get(key) : undefined;
    if (at == null) {
      if (key) byKey.set(key, out.length);
      out.push({ ...entry, tools: [entry.tool] });
      continue;
    }
    const merged = out[at];
    const tools = [...merged.tools, entry.tool];
    const count = tools.length;
    const base = merged.row.parts.filter((part) => part.tone !== "muted" || !part.text.endsWith(" 处"));
    const representative = tools.find((tool) => tool.status === "running" || tool.status === "pending")
      ?? tools.find((tool) => tool.status === "failed")
      ?? entry.tool;
    const active = representative.status === "running" || representative.status === "pending";
    const parts = base.map((part, index) => (index === 0 && part.tone === "verb" ? { ...part, text: active ? "正在读取" : "读取" } : part));
    out[at] = {
      ...merged,
      tool: representative,
      tools,
      row: { ...merged.row, count, parts: [...parts, { text: ` · ${count} 处`, tone: "muted" }] },
    };
  }
  return out;
}

export interface TurnHeaderStats {
  explore: number;
  command: number;
  agents: number;
}

export function formatTurnHeader(status: string, durationMs: number | undefined, stats: TurnHeaderStats): string {
  const duration = durationMs == null ? "" : formatTurnDuration(durationMs);
  const lead = status === "failed" ? "执行失败"
    : status === "cancelled" || status === "canceled" ? "已取消"
      : status === "interrupted" || status === "aborted" ? "已中断"
        : duration ? "已工作" : "工作过程";
  const first = status === "failed" || status === "cancelled" || status === "canceled" || status === "interrupted" || status === "aborted"
    ? [lead, duration]
    : [duration ? `${lead} ${duration}` : lead];
  return [
    ...first,
    stats.explore ? `探索 ${stats.explore} 个文件` : "",
    stats.command ? `运行 ${stats.command} 条命令` : "",
    stats.agents ? `${stats.agents} 个子代理` : "",
  ].filter(Boolean).join(" · ");
}

export function reasoningSummaryTitle(text: string): string {
  const match = /^\s*\*\*([^*\n]+?)\*\*/.exec(text || "");
  return match ? match[1].trim() : "";
}

export function toolTimedOut(tool: PresentableTool): boolean {
  if (tool.status !== "failed") return false;
  const text = `${String(tool.error || "")}\n${String(tool.outputSummary || "").slice(0, 400)}`;
  return /timed?[ _-]?out|timeout|超时/.test(text);
}

export function toolOutputText(tool: PresentableTool): string {
  const raw = String(tool.outputSummary || "").trim();
  if (!raw) return "";
  if (raw.startsWith("{") || raw.startsWith("[") || raw.startsWith("\"")) {
    try {
      const parsed = JSON.parse(raw) as unknown;
      if (typeof parsed === "string") return parsed;
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        const row = parsed as Record<string, unknown>;
        const text = str(row.output ?? row.stdout ?? row.result ?? row.text ?? row.content);
        const stderr = str(row.stderr);
        if (text || stderr) return [text, stderr].filter(Boolean).join("\n");
      }
    } catch {
      return raw;
    }
  }
  return raw;
}
