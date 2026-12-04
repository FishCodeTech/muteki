export type CommandIntent = "search" | "list" | "read" | "query" | "run";

export interface CommandDescription {
  intent: CommandIntent;
  verb: string;
  target: string;
  detail?: string;
  paths: string[];
  explore: boolean;
}

interface Analysis {
  intent: CommandIntent;
  target: string;
  detail?: string;
  paths: string[];
}

const VERBS: Record<CommandIntent, string> = {
  search: "搜索",
  list: "列出",
  read: "读取",
  query: "查询",
  run: "运行",
};

const PIPE_FILTERS = new Set(["head", "tail", "sort", "uniq", "wc", "cut", "tr", "nl", "column", "less", "more", "grep", "rg", "cat", "tee"]);
const PREFIX_WORDS = new Set(["sudo", "time", "nohup", "command", "env", "nice", "exec"]);
const SEARCH_VALUE_FLAGS = new Set([
  "-e", "-f", "-g", "-t", "-T", "-A", "-B", "-C", "-m", "-j", "-d",
  "--regexp", "--file", "--glob", "--iglob", "--type", "--type-not", "--max-count", "--context",
  "--after-context", "--before-context", "--max-depth", "--threads", "--max-columns", "--include", "--exclude", "--exclude-dir",
]);
const FD_VALUE_FLAGS = new Set(["-e", "-E", "-t", "-d", "-j", "-x", "-X", "--extension", "--exclude", "--type", "--max-depth", "--threads"]);
const LINES_VALUE_FLAGS = new Set(["-n", "-c", "-s", "--lines", "--bytes"]);
const BAT_VALUE_FLAGS = new Set(["-r", "-l", "--line-range", "--language", "--theme"]);
const TREE_VALUE_FLAGS = new Set(["-L", "-I", "-P", "--level", "--ignore"]);
const PSQL_VALUE_FLAGS = new Set([
  "-c", "-f", "-h", "-p", "-U", "-d", "-o", "-F", "-R", "-v", "-P",
  "--command", "--file", "--host", "--port", "--username", "--dbname", "--output",
]);
const MYSQL_VALUE_FLAGS = new Set(["-u", "-h", "-P", "-e", "-D", "-S", "--user", "--host", "--port", "--execute", "--database", "--socket"]);
const SQLITE_VALUE_FLAGS = new Set(["-cmd", "-init", "-separator", "-newline", "-nullvalue", "-vfs"]);
const NO_VALUE_FLAGS = new Set<string>();

export function stripCommandWrapper(command: string): string {
  const trimmed = command.trim();
  const wrapped = /^(?:\/bin\/)?(?:ba|z)?sh\s+-l?c\s+(['"])([\s\S]*)\1$/.exec(trimmed);
  return wrapped ? wrapped[2] : trimmed;
}

function baseName(path: string): string {
  const normalized = path.replace(/\\/g, "/").replace(/\/+$/, "");
  return normalized.split("/").filter(Boolean).at(-1) || path;
}

function compactText(value: string, max: number): string {
  const single = value.replace(/\s+/g, " ").trim();
  return single.length > max ? `${single.slice(0, max - 1)}…` : single;
}

interface ShellScan {
  commands: string[][];
  raws: string[];
  ops: string[];
}

function scanShell(source: string): ShellScan {
  const commands: string[][] = [];
  const raws: string[] = [];
  const ops: string[] = [];
  let words: string[] = [];
  let word = "";
  let inWord = false;
  let quote = "";
  let start = 0;
  const endWord = () => {
    if (!inWord) return;
    words.push(word);
    word = "";
    inWord = false;
  };
  const endCommand = (op: string, at: number, next: number) => {
    endWord();
    if (words.length) {
      commands.push(words);
      raws.push(source.slice(start, at).trim());
      ops.push(op);
    }
    words = [];
    start = next;
  };
  for (let index = 0; index < source.length; index += 1) {
    const ch = source[index];
    if (quote) {
      if (ch === quote) quote = "";
      else if (ch === "\\" && quote === "\"" && /["\\$`]/.test(source[index + 1] ?? "")) word += source[++index];
      else word += ch;
      continue;
    }
    if (ch === "'" || ch === "\"") {
      quote = ch;
      inWord = true;
      continue;
    }
    if (ch === "\\" && index + 1 < source.length) {
      word += source[++index];
      inWord = true;
      continue;
    }
    if (ch === "\n" || ch === ";") {
      endCommand(";", index, index + 1);
      continue;
    }
    if (/\s/.test(ch)) {
      endWord();
      continue;
    }
    if (ch === "&" && source[index + 1] === "&") {
      endCommand("&&", index, index + 2);
      index += 1;
      continue;
    }
    if (ch === "|") {
      if (source[index + 1] === "|") {
        endCommand("||", index, index + 2);
        index += 1;
      } else {
        endCommand("|", index, index + 1);
      }
      continue;
    }
    word += ch;
    inWord = true;
  }
  endWord();
  if (words.length) {
    commands.push(words);
    raws.push(source.slice(start).trim());
    ops.push("");
  }
  return { commands, raws, ops };
}

const HARMLESS_REDIRECT = /^(?:\d*>>?\/dev\/null|\d*>&\d|&>\/dev\/null)$/;
const ANY_REDIRECT = /^\d*(?:>>?|<)/;

function splitRedirects(tokens: string[]): { args: string[]; unsafe: boolean } {
  const args: string[] = [];
  let unsafe = false;
  for (let index = 0; index < tokens.length; index += 1) {
    const token = tokens[index];
    if (HARMLESS_REDIRECT.test(token)) continue;
    if (/^\d*>>?$/.test(token) && tokens[index + 1] === "/dev/null") {
      index += 1;
      continue;
    }
    if (ANY_REDIRECT.test(token)) {
      unsafe = true;
      continue;
    }
    args.push(token);
  }
  return { args, unsafe };
}

function skipPrefix(tokens: string[]): string[] {
  let index = 0;
  while (index < tokens.length) {
    const token = tokens[index];
    if (/^[A-Za-z_][A-Za-z0-9_]*=/.test(token) || PREFIX_WORDS.has(token)) {
      index += 1;
      continue;
    }
    if (token === "timeout" && /^\d/.test(tokens[index + 1] ?? "")) {
      index += 2;
      continue;
    }
    break;
  }
  return tokens.slice(index);
}

function positionals(args: string[], valueFlags: Set<string>): string[] {
  const out: string[] = [];
  for (let index = 0; index < args.length; index += 1) {
    const arg = args[index];
    if (arg === "--") {
      out.push(...args.slice(index + 1));
      break;
    }
    if (arg.startsWith("-") && arg.length > 1) {
      if (!arg.includes("=") && valueFlags.has(arg)) index += 1;
      continue;
    }
    out.push(arg);
  }
  return out;
}

function flagValue(args: string[], names: string[]): string | undefined {
  for (let index = 0; index < args.length; index += 1) {
    const arg = args[index];
    for (const name of names) {
      if (arg === name && index + 1 < args.length) return args[index + 1];
      if (name.startsWith("--") && arg.startsWith(`${name}=`)) return arg.slice(name.length + 1);
    }
  }
  return undefined;
}

function pathList(paths: string[], fallback: string): string {
  if (!paths.length) return fallback;
  return compactText(paths.join(", "), 56);
}

function fileLabel(paths: string[]): string {
  const names = paths.map(baseName);
  if (names.length <= 2) return names.join("、");
  return `${names.slice(0, 2).join("、")} 等 ${names.length} 个文件`;
}

function analyzeSearch(args: string[]): Analysis | null {
  if (args.includes("--files")) {
    const paths = positionals(args, SEARCH_VALUE_FLAGS);
    return { intent: "list", target: pathList(paths, "."), paths: paths.length ? paths : ["."] };
  }
  const positional = positionals(args, SEARCH_VALUE_FLAGS);
  const pattern = flagValue(args, ["-e", "--regexp"]) ?? positional.shift();
  if (!pattern) return null;
  return {
    intent: "search",
    target: compactText(pattern, 48),
    detail: positional.length ? pathList(positional, "") : undefined,
    paths: positional,
  };
}

function analyzeFind(args: string[]): Analysis {
  const paths: string[] = [];
  for (const arg of args) {
    if (arg.startsWith("-") || arg === "(" || arg === "!") break;
    paths.push(arg);
  }
  const pattern = flagValue(args, ["-name", "-iname", "-path", "-regex"]);
  return {
    intent: "list",
    target: pathList(paths, "."),
    detail: pattern ? compactText(pattern, 40) : undefined,
    paths: paths.length ? paths : ["."],
  };
}

function analyzeFd(args: string[]): Analysis {
  const positional = positionals(args, FD_VALUE_FLAGS);
  const pattern = positional[0];
  const paths = positional.slice(1);
  return {
    intent: "list",
    target: pathList(paths, "."),
    detail: pattern ? compactText(pattern, 40) : undefined,
    paths: paths.length ? paths : ["."],
  };
}

function analyzeLs(args: string[], valueFlags: Set<string>): Analysis {
  const paths = positionals(args, valueFlags);
  return { intent: "list", target: pathList(paths, "."), paths: paths.length ? paths : ["."] };
}

function analyzeRead(args: string[], valueFlags: Set<string>): Analysis | null {
  const files = positionals(args, valueFlags);
  if (!files.length) return null;
  return { intent: "read", target: fileLabel(files), paths: files };
}

function analyzeSed(args: string[]): Analysis | null {
  if (!args.some((arg) => /^-[a-zA-Z]*n/.test(arg) && !arg.startsWith("--")) && !args.includes("--quiet") && !args.includes("--silent")) return null;
  if (args.some((arg) => arg === "--in-place" || /^-[a-zA-Z]*i/.test(arg) && !arg.startsWith("--"))) return null;
  const hasScriptFlag = args.some((arg) => arg === "-e" || arg === "-f" || arg === "--expression" || arg === "--file");
  const positional = positionals(args, new Set(["-e", "-f", "--expression", "--file"]));
  const files = hasScriptFlag ? positional : positional.slice(1);
  if (!files.length) return null;
  return { intent: "read", target: fileLabel(files), paths: files };
}

function databaseFromUrl(value: string): string {
  try {
    const parsed = new URL(value);
    const name = parsed.pathname.replace(/^\/+/, "");
    return name || parsed.hostname;
  } catch {
    return value;
  }
}

function analyzeQuery(name: string, args: string[]): Analysis {
  let database = "";
  if (name === "psql") {
    const named = flagValue(args, ["-d", "--dbname"]);
    const first = positionals(args, PSQL_VALUE_FLAGS)[0];
    const raw = named ?? first ?? "";
    database = /^[a-z]+:\/\//.test(raw) ? databaseFromUrl(raw) : raw;
  } else if (name === "mysql" || name === "mariadb") {
    database = flagValue(args, ["-D", "--database"]) ?? positionals(args, MYSQL_VALUE_FLAGS)[0] ?? "";
  } else {
    const file = positionals(args, SQLITE_VALUE_FLAGS)[0];
    database = file ? baseName(file) : "";
  }
  return { intent: "query", target: database ? compactText(database, 40) : "数据库", paths: [] };
}

function analyze(tokens: string[]): Analysis | null {
  const name = baseName(tokens[0] ?? "");
  const args = tokens.slice(1);
  switch (name) {
    case "rg": case "grep": case "egrep": case "fgrep": case "ag": case "ack":
      return analyzeSearch(args);
    case "git":
      if (args[0] === "grep") return analyzeSearch(args.slice(1));
      if (args[0] === "ls-files") return { intent: "list", target: ".", paths: ["."] };
      return null;
    case "find":
      return analyzeFind(args);
    case "fd": case "fdfind":
      return analyzeFd(args);
    case "ls": case "dir": case "eza": case "exa": case "lsd":
      return analyzeLs(args, NO_VALUE_FLAGS);
    case "tree":
      return analyzeLs(args, TREE_VALUE_FLAGS);
    case "cat": case "less": case "more": case "nl": case "tac":
      return analyzeRead(args, NO_VALUE_FLAGS);
    case "head": case "tail":
      return analyzeRead(args, LINES_VALUE_FLAGS);
    case "bat": case "batcat":
      return analyzeRead(args, BAT_VALUE_FLAGS);
    case "sed":
      return analyzeSed(args);
    case "sqlite3": case "sqlite": case "psql": case "mysql": case "mariadb": case "duckdb":
      return analyzeQuery(name, args);
    default:
      return null;
  }
}

function runLabel(raw: string, extra: boolean): string {
  const withoutPath = raw.replace(/^(?:\S*\/)?(\S+)/, "$1");
  return `${compactText(withoutPath, 56)}${extra ? " …" : ""}`;
}

export function describeCommand(command: string): CommandDescription {
  const source = stripCommandWrapper(command);
  const scan = scanShell(source);
  let first = 0;
  while (
    first < scan.commands.length - 1
    && scan.commands[first][0] === "cd"
    && (scan.ops[first] === "&&" || scan.ops[first] === ";")
  ) first += 1;
  const head = splitRedirects(skipPrefix(scan.commands[first] ?? []));
  const rest = scan.commands.slice(first + 1).map((tokens) => splitRedirects(skipPrefix(tokens)));
  const simple = !/\$\(|`|<</.test(source)
    && !head.unsafe
    && scan.ops.slice(first, -1).every((op) => op === "|")
    && rest.every((stage) => !stage.unsafe && PIPE_FILTERS.has(baseName(stage.args[0] ?? "")));
  const analysis = simple ? analyze(head.args) : null;
  if (analysis) {
    return {
      ...analysis,
      verb: VERBS[analysis.intent],
      explore: analysis.intent !== "query",
    };
  }
  const raw = scan.raws[first] || source;
  return {
    intent: "run",
    verb: VERBS.run,
    target: runLabel(raw, scan.commands.length - first > 1),
    paths: [],
    explore: false,
  };
}
