/**
 * One MCP server, read from any client's config and written for any other's. Every file, field and command
 * is from the client's own documentation, read on 1 January 2027 (`source`).
 */
export type ClientId = "claude-code" | "claude-desktop" | "cursor" | "vscode" | "codex" | "windsurf" | "zed" | "json";
export type Os = "mac" | "windows" | "linux";

/** Secrets are written `${NAME}` here, whatever the client writes them as. */
export interface McpServer {
  name: string;
  remote: boolean;
  url: string;
  /** Old servers speak SSE: nearly all speak HTTP now. */
  sse?: boolean;
  headers: [string, string][];
  command: string;
  args: string[];
  env: [string, string][];
}

interface Place {
  /** Who it's for: this project, or everything on this computer. */
  for: string;
  path: string | Record<Os, string>;
}
export interface Client {
  id: ClientId;
  name: string;
  places: readonly Place[];
  /** After the file is saved. */
  then: string;
  source: string;
}

export const CLIENTS: readonly Client[] = [
  {
    id: "claude-code",
    name: "Claude Code",
    places: [
      { for: "This project, shared with everybody in it", path: ".mcp.json" },
      { for: "All your projects", path: { mac: "~/.claude.json", linux: "~/.claude.json", windows: "%USERPROFILE%\\.claude.json" } },
    ],
    then: "Start Claude Code again and type /mcp. It asks once before it uses a server from a project’s file, and that’s where you sign in too.",
    source: "https://code.claude.com/docs/en/mcp",
  },
  {
    id: "claude-desktop",
    name: "Claude Desktop",
    places: [{ for: "This computer", path: { mac: "~/Library/Application Support/Claude/claude_desktop_config.json", windows: "%APPDATA%\\Claude\\claude_desktop_config.json", linux: "~/.config/Claude/claude_desktop_config.json" } }],
    then: "Quit Claude Desktop completely and open it again. It reads the file only when it starts.",
    source: "https://modelcontextprotocol.io/docs/develop/connect-local-servers",
  },
  {
    id: "cursor",
    name: "Cursor",
    places: [
      { for: "This project", path: ".cursor/mcp.json" },
      { for: "All your projects", path: { mac: "~/.cursor/mcp.json", linux: "~/.cursor/mcp.json", windows: "%USERPROFILE%\\.cursor\\mcp.json" } },
    ],
    then: "Open Cursor’s settings, then MCP. The server is in the list, with a button to sign in when it needs one.",
    source: "https://cursor.com/docs/mcp",
  },
  {
    id: "vscode",
    name: "VS Code",
    places: [
      { for: "This workspace", path: ".mcp.json" },
      { for: "All your workspaces", path: { mac: "~/.copilot/mcp-config.json", linux: "~/.copilot/mcp-config.json", windows: "%USERPROFILE%\\.copilot\\mcp-config.json" } },
    ],
    then: "Run “Chat: Open Customizations” from the command palette and pick MCP Servers. It’s in the list there. The older .vscode/mcp.json goes away in February 2027.",
    source: "https://code.visualstudio.com/docs/agents/reference/mcp-configuration",
  },
  {
    id: "codex",
    name: "Codex",
    places: [
      { for: "This computer", path: { mac: "~/.codex/config.toml", linux: "~/.codex/config.toml", windows: "%USERPROFILE%\\.codex\\config.toml" } },
      { for: "This project, once you trust it", path: ".codex/config.toml" },
    ],
    then: "Start Codex again and type /mcp. The ChatGPT app, the command line and the editor extension read the same file.",
    source: "https://learn.chatgpt.com/docs/extend/mcp",
  },
  {
    id: "windsurf",
    name: "Windsurf",
    places: [
      { for: "This computer", path: { mac: "~/.config/devin/mcp_config.json", linux: "~/.config/devin/mcp_config.json", windows: "%APPDATA%\\devin\\mcp_config.json" } },
      { for: "This project", path: ".devin/mcp_config.json" },
    ],
    then: "Windsurf is called Devin Desktop now, which is why the folder is devin. Open its MCP settings to see the server and sign in.",
    source: "https://docs.devin.ai/cli/extensibility/mcp/configuration",
  },
  {
    id: "zed",
    name: "Zed",
    places: [{ for: "This computer, inside your settings", path: { mac: "~/.config/zed/settings.json", linux: "~/.config/zed/settings.json", windows: "%APPDATA%\\Zed\\settings.json" } }],
    then: "Zed reads the settings as you save them. Its dot in the agent panel’s settings is green when it runs.",
    source: "https://zed.dev/docs/ai/mcp",
  },
  {
    id: "json",
    name: "Another client",
    places: [{ for: "Most clients read this shape", path: "mcp.json" }],
    then: "Look up where your client keeps its file. Some want serverUrl or httpUrl in place of url.",
    source: "https://modelcontextprotocol.io/docs/develop/connect-local-servers",
  },
];
export const clientOf = (id: string): Client => CLIENTS.find((c) => c.id === id) ?? CLIENTS[0]!;
export const pathOn = (p: Place, os: Os) => (typeof p.path === "string" ? p.path : p.path[os]);

// Writing

const REF = /\$\{([A-Za-z_]\w*)(?::-([^}]*))?\}/g;
const whole = (v: string) => /^\$\{([A-Za-z_]\w*)\}$/.exec(v)?.[1];
/** Letters, digits, - and _: the names every client takes. */
export const safeName = (s: string) => s.trim().replace(/[^\w-]+/g, "-").replace(/^-+|-+$/g, "") || "server";
const pairs = (p: readonly [string, string][], to = (v: string) => v) => Object.fromEntries(p.filter(([k]) => k.trim()).map(([k, v]) => [k.trim(), to(v)]));
const full = (o: Record<string, unknown>) => Object.fromEntries(Object.entries(o).filter(([, v]) => v !== undefined && !(Array.isArray(v) && !v.length) && !(v && typeof v === "object" && !Object.keys(v).length)));
const json = (key: string, s: McpServer, entry: object) => `${JSON.stringify({ [key]: { [safeName(s.name)]: entry } }, null, 2)}\n`;

export interface Written {
  /** What goes in the file. Null: this client doesn't keep this kind of server in a file. */
  config: string | null;
  lang: "json" | "toml";
  /** Does the same from a terminal. */
  command?: string;
  /** What to know before it works. */
  notes: string[];
  /** In place of a file. */
  steps?: string[];
}

const sh = (s: string) => (/^[\w@%+=:,./-]+$/.test(s) ? s : `'${s.replace(/'/g, `'\\''`)}'`);

/** A value Codex reads from the environment, as the setting it has for that. */
function codex(s: McpServer): Written {
  const q = (v: string) => JSON.stringify(v);
  const key = (k: string) => (/^[\w-]+$/.test(k) ? k : q(k));
  const table = (p: [string, string][]) => `{ ${p.map(([k, v]) => `${key(k)} = ${q(v)}`).join(", ")} }`;
  const name = safeName(s.name);
  const out = [`[mcp_servers.${name}]`];
  const notes: string[] = [];
  const cmd = ["codex mcp add", name];
  if (s.remote) {
    const bearer = s.headers.map(([k, v]) => (k.trim().toLowerCase() === "authorization" ? /^Bearer \$\{([A-Za-z_]\w*)\}$/.exec(v)?.[1] : undefined)).find(Boolean);
    const rest = s.headers.filter(([k, v]) => k.trim() && !(bearer && k.trim().toLowerCase() === "authorization" && v.includes(bearer)));
    const fromEnv = rest.flatMap(([k, v]): [string, string][] => (whole(v) ? [[k.trim(), whole(v)!]] : []));
    const fixed = rest.filter(([, v]) => !whole(v)).map(([k, v]): [string, string] => [k.trim(), v]);
    out.push(`url = ${q(s.url)}`);
    if (bearer) out.push(`bearer_token_env_var = ${q(bearer)}`);
    if (fromEnv.length) out.push(`env_http_headers = ${table(fromEnv)}`);
    if (fixed.length) out.push(`http_headers = ${table(fixed)}`);
    if (fixed.some(([, v]) => v.match(REF))) notes.push("Codex reads a header from the environment only as a whole. Put the full text of the header in a variable of its own.");
    if (s.sse) notes.push("Codex speaks HTTP to remote servers. Ask whoever runs this one for its HTTP address.");
    cmd.push("--url", sh(s.url), ...(bearer ? ["--bearer-token-env-var", bearer] : []));
    return { config: `${out.join("\n")}\n`, lang: "toml", notes, command: rest.length ? undefined : cmd.join(" ") };
  }
  const vars = s.env.flatMap(([k, v]) => (whole(v) === k.trim() ? [k.trim()] : []));
  const fixed = s.env.filter(([k, v]) => k.trim() && whole(v) !== k.trim()).map(([k, v]): [string, string] => [k.trim(), v]);
  out.push(`command = ${q(s.command)}`);
  if (s.args.length) out.push(`args = [${s.args.map(q).join(", ")}]`);
  if (vars.length) out.push(`env_vars = [${vars.map(q).join(", ")}]`);
  if (fixed.length) out.push(`env = ${table(fixed)}`);
  if (fixed.some(([, v]) => v.match(REF))) notes.push("Codex hands a variable on only under its own name. Write the value itself, or rename your variable.");
  for (const [k, v] of fixed) cmd.push("--env", sh(`${k}=${v}`));
  cmd.push("--", sh(s.command), ...s.args.map(sh));
  return { config: `${out.join("\n")}\n`, lang: "toml", notes, command: vars.length ? undefined : cmd.join(" ") };
}

export function writeFor(id: ClientId, s: McpServer): Written {
  const values = [...s.headers, ...s.env].map(([, v]) => v);
  const refs = values.some((v) => v.match(REF));
  const notes: string[] = [];
  const named = safeName(s.name);
  if (named !== s.name.trim()) notes.push(`The name is ${named} here. Letters, numbers, - and _ work in every client.`);
  const local = (to?: (v: string) => string, first: object = {}) => full({ ...first, command: s.command, args: s.args, env: pairs(s.env, to) });
  const envRef = (v: string) => v.replace(REF, (_, n: string) => `\${env:${n}}`);
  const done = (w: Omit<Written, "notes"> & { notes?: string[] }): Written => ({ ...w, notes: [...notes, ...(w.notes ?? [])] });

  switch (id) {
    case "claude-code": {
      const cmd = s.remote
        ? ["claude mcp add --transport", s.sse ? "sse" : "http", named, sh(s.url), ...s.headers.filter(([k]) => k.trim()).flatMap(([k, v]) => ["--header", sh(`${k.trim()}: ${v}`)])]
        : // Something has to stand between --env and the name, or the name is read as another variable.
          ["claude mcp add", ...s.env.filter(([k]) => k.trim()).flatMap(([k, v]) => ["--env", sh(`${k.trim()}=${v}`)]), "--transport stdio", named, "--", sh(s.command), ...s.args.map(sh)];
      return done({ config: json("mcpServers", s, s.remote ? full({ type: s.sse ? "sse" : "http", url: s.url, headers: pairs(s.headers) }) : local()), lang: "json", command: cmd.join(" "), notes: refs ? ["Claude Code fills in ${NAME} from the environment it was started in."] : [] });
    }
    case "claude-desktop":
      if (s.remote) {
        return done({
          config: null,
          lang: "json",
          steps: ["In Claude’s settings, open Connectors and press Add, then Add custom connector.", `Paste ${s.url}`, s.headers.length ? "Choose how it signs in, and add the headers there." : "Press Connect and sign in. Without a sign-in, choose No sign-in."],
          notes: ["Claude Desktop’s file is for servers that run on your computer. A remote one is a connector, and has to be reachable from the internet."],
        });
      }
      return done({ config: json("mcpServers", s, local()), lang: "json", notes: refs ? ["Claude Desktop doesn’t fill in ${NAME}. Put the value itself there, and keep the file to yourself."] : [] });
    case "cursor":
      return done({ config: json("mcpServers", s, s.remote ? full({ url: s.url, headers: pairs(s.headers, envRef) }) : local(envRef, { type: "stdio" })), lang: "json" });
    case "vscode":
      return done({ config: json("mcpServers", s, s.remote ? full({ type: s.sse ? "sse" : "http", url: s.url, headers: pairs(s.headers), tools: ["*"] }) : full({ ...local(undefined, { type: "stdio" }), tools: ["*"] })), lang: "json" });
    case "codex": {
      const w = codex(s);
      return done(w);
    }
    case "windsurf": {
      const cmd = s.remote
        ? ["devin mcp add", named, sh(s.url), ...s.headers.filter(([k]) => k.trim()).flatMap(([k, v]) => ["-H", sh(`${k.trim()}: ${envRef(v)}`)])]
        : ["devin mcp add", named, ...s.env.filter(([k]) => k.trim()).flatMap(([k, v]) => ["-e", sh(`${k.trim()}=${envRef(v)}`)]), "--", sh(s.command), ...s.args.map(sh)];
      return done({ config: json("mcpServers", s, s.remote ? full({ url: s.url, transport: s.sse ? "sse" : "http", headers: pairs(s.headers, envRef) }) : local(envRef)), lang: "json", command: cmd.join(" ") });
    }
    case "zed":
      return done({ config: json("context_servers", s, s.remote ? full({ url: s.url, headers: pairs(s.headers) }) : local()), lang: "json", notes: refs ? ["Zed’s documentation has no way to read a variable here. Put the value itself there, and don’t share your settings file."] : [] });
    case "json":
      return done({ config: json("mcpServers", s, s.remote ? full({ type: s.sse ? "sse" : "http", url: s.url, headers: pairs(s.headers) }) : local()), lang: "json" });
  }
}

// Reading

/** Comments and a comma before a closing bracket, as VS Code, Cursor and Zed allow. */
function jsonc(text: string): unknown {
  let out = "";
  for (let i = 0; i < text.length; i++) {
    const c = text[i]!;
    if (c === '"') {
      const from = i++;
      while (i < text.length && text[i] !== '"') i += text[i] === "\\" ? 2 : 1;
      out += text.slice(from, i + 1);
    } else if (c === "/" && text[i + 1] === "/") {
      while (i < text.length && text[i] !== "\n") i++;
      out += "\n";
    } else if (c === "/" && text[i + 1] === "*") {
      i = text.indexOf("*/", i) < 0 ? text.length : text.indexOf("*/", i) + 1;
    } else if (c === "}" || c === "]") out = out.trimEnd().replace(/,$/, "") + c;
    else out += c;
  }
  return JSON.parse(out);
}

/** The TOML a Codex config is made of: tables, texts, lists and inline tables. */
function toml(text: string): Record<string, unknown> {
  const root: Record<string, unknown> = Object.create(null);
  let at = 0;
  const fail = () => new Error(`line ${text.slice(0, at).split("\n").length}`);
  const space = (lines = false) => {
    for (; at < text.length; at++) {
      if (text[at] === "#") while (at < text.length - 1 && text[at + 1] !== "\n") at++;
      else if (!(lines ? /\s/ : /[ \t\r]/).test(text[at]!)) break;
    }
  };
  const str = (): string => {
    const q = text[at]!;
    const long = text.startsWith(q.repeat(3), at);
    const end = long ? q.repeat(3) : q;
    at += end.length;
    if (long && text[at] === "\n") at++;
    let out = "";
    for (; !text.startsWith(end, at); at++) {
      if (at >= text.length || (!long && text[at] === "\n")) throw fail();
      if (q === '"' && text[at] === "\\") {
        at++;
        out += ({ n: "\n", t: "\t", r: "\r" } as Record<string, string>)[text[at]!] ?? text[at];
      } else out += text[at];
    }
    at += end.length;
    return out;
  };
  const path = (): string[] => {
    const out: string[] = [];
    for (;;) {
      space();
      if (text[at] === '"' || text[at] === "'") out.push(str());
      else {
        const m = /^[\w-]+/.exec(text.slice(at, at + 200));
        if (!m) throw fail();
        out.push(m[0]);
        at += m[0].length;
      }
      space();
      if (text[at] !== ".") return out;
      at++;
    }
  };
  const dig = (from: Record<string, unknown>, keys: string[]) => {
    for (const k of keys) from = (from[k] && typeof from[k] === "object" ? from[k] : (from[k] = Object.create(null))) as Record<string, unknown>;
    return from;
  };
  const value = (): unknown => {
    space();
    const c = text[at];
    if (c === '"' || c === "'") return str();
    if (c === "[") {
      const out: unknown[] = [];
      for (at++, space(true); text[at] !== "]"; space(true)) {
        if (at >= text.length) throw fail();
        out.push(value());
        space(true);
        if (text[at] === ",") at++;
      }
      at++;
      return out;
    }
    if (c === "{") {
      const out: Record<string, unknown> = Object.create(null);
      for (at++, space(true); text[at] !== "}"; space(true)) {
        if (at >= text.length) throw fail();
        const keys = path();
        if (text[at] !== "=") throw fail();
        at++;
        dig(out, keys.slice(0, -1))[keys.at(-1)!] = value();
        space(true);
        if (text[at] === ",") at++;
      }
      at++;
      return out;
    }
    const m = /^[^\s,\]}#]+/.exec(text.slice(at, at + 200));
    if (!m) throw fail();
    at += m[0].length;
    return m[0] === "true" ? true : m[0] === "false" ? false : Number.isNaN(Number(m[0])) ? m[0] : Number(m[0]);
  };
  let table = root;
  for (space(true); at < text.length; space(true)) {
    if (text[at] === "[") {
      const list = text[at + 1] === "[";
      at += list ? 2 : 1;
      table = dig(root, path());
      if (text[at] !== "]") throw fail();
      at += list ? 2 : 1;
      continue;
    }
    const keys = path();
    if (text[at] !== "=") throw fail();
    at++;
    dig(table, keys.slice(0, -1))[keys.at(-1)!] = value();
  }
  return root;
}

const isMap = (v: unknown): v is Record<string, unknown> => !!v && typeof v === "object" && !Array.isArray(v);
const text = (v: unknown) => (typeof v === "string" ? v : typeof v === "number" || typeof v === "boolean" ? String(v) : "");
/** Every client's way to name a variable, as `${NAME}`. */
const refs = (v: string) => v.replace(/\$\{env:([A-Za-z_]\w*)\}/g, "${$1}").replace(/\$\{input:([\w-]+)\}/g, (_, n: string) => `\${${n.replace(/-/g, "_").toUpperCase()}}`);
const list = (v: unknown): [string, string][] => (isMap(v) ? Object.entries(v).map(([k, x]) => [k, refs(text(x))]) : []);

export interface Pasted {
  servers: McpServer[];
  /** Whose config it looks like. */
  from: string;
}

function server(name: string, v: Record<string, unknown>): McpServer | null {
  const url = text(v.url) || text(v.serverUrl) || text(v.httpUrl);
  const headers = [...list(v.headers), ...list(v.http_headers), ...(isMap(v.env_http_headers) ? Object.entries(v.env_http_headers).map(([k, x]): [string, string] => [k, `\${${text(x)}}`]) : [])];
  if (v.bearer_token_env_var) headers.push(["Authorization", `Bearer \${${text(v.bearer_token_env_var)}}`]);
  if (url) return { name, remote: true, url, sse: [v.type, v.transport].includes("sse") || undefined, headers, command: "", args: [], env: [] };
  // Zed once kept the command in a table of its own.
  const at = isMap(v.command) ? { command: v.command.path, args: v.command.args, env: v.command.env } : v;
  const command = text(at.command);
  if (!command) return null;
  const args = Array.isArray(at.args) ? at.args.map((a) => refs(text(a))) : [];
  const env = [...list(at.env), ...(Array.isArray(v.env_vars) ? v.env_vars.map((n): [string, string] => [isMap(n) ? text(n.name) : text(n), `\${${isMap(n) ? text(n.name) : text(n)}}`]) : [])];
  // mcp-remote is a bridge for clients that can't reach a remote server themselves: what's behind it is the server.
  const bridge = args.findIndex((a) => /^mcp-remote(@|$)/.test(a));
  const behind = bridge < 0 ? undefined : args.slice(bridge + 1).find((a) => /^https?:\/\//.test(a));
  if (behind) {
    const given = args.flatMap((a, i): [string, string][] => {
      const m = args[i - 1] === "--header" ? /^([^:]+):\s*(.*)$/.exec(a) : null;
      // `Authorization:${AUTH}` with the whole header in the environment is how its docs get around spaces.
      return m ? [[m[1]!, m[2]!.replace(REF, (ref, n: string) => env.find(([k]) => k === n)?.[1] ?? ref)]] : [];
    });
    return { name, remote: true, url: behind, sse: /\/sse\/?$/.test(behind) || undefined, headers: given, command: "", args: [], env: [] };
  }
  return { name, remote: false, url: "", headers: [], command, args, env };
}

export function readConfig(raw: string): Pasted | { error: string } {
  const s = raw.trim();
  if (!s) return { error: "Paste a config with at least one server in it." };
  let root: unknown;
  let from = "JSON";
  const looksToml = !/^[{"]/.test(s) && /^\s*\[{1,2}["\w]/m.test(s);
  try {
    if (looksToml) {
      root = toml(s);
      from = "Codex";
    } else {
      // A piece out of the middle of a file is read as if its brackets were there.
      const t = s.replace(/,\s*$/, "");
      root = jsonc(/^"/.test(t) ? `{${t}}` : t);
    }
  } catch (e) {
    return { error: looksToml ? `This isn’t valid TOML (${(e as Error).message}).` : "This isn’t valid JSON. Look for a missing comma, quote or closing bracket." };
  }
  if (!isMap(root)) return { error: "I can’t find a server in this." };
  const key = ["mcpServers", "servers", "context_servers", "mcp_servers"].find((k) => isMap((root as Record<string, unknown>)[k]));
  if (key === "servers") from = "VS Code, the older file";
  else if (key === "context_servers") from = "Zed";
  const map = key ? (root[key] as Record<string, unknown>) : server("server", root) ? { server: root } : root;
  const servers = Object.entries(map).flatMap(([name, v]) => (isMap(v) ? (server(name, v) ?? []) : []));
  return servers.length ? { servers, from } : { error: "I can’t find a server in this. One has a url, or a command." };
}

// Arguments as one line, and what of a server may be in a link

export const joinArgs = (args: readonly string[]) => args.map((a) => (/^[^\s"'\\]+$/.test(a) ? a : `"${a.replace(/["\\]/g, "\\$&")}"`)).join(" ");
export function splitArgs(line: string): string[] {
  const out: string[] = [];
  for (const m of line.matchAll(/(?:"(?:\\.|[^"\\])*"?|'[^']*'?|\\.|[^\s"'\\]|\\$)+/g)) {
    out.push(m[0].replace(/"((?:\\.|[^"\\])*)"?|'([^']*)'?|\\(.)/g, (_, d?: string, s?: string, c?: string) => (d !== undefined ? d.replace(/\\(.)/g, "$1") : (s ?? c ?? ""))));
  }
  return out;
}

const SECRET = /key|token|secret|passw|auth|credential/i;
/** Long, and with letters and digits mixed: that's what a key looks like. */
const keyish = (s: string) => s.split(/[^A-Za-z0-9_-]+/).some((w) => w.length >= 20 && /\d/.test(w) && /[A-Za-z]/.test(w));

/**
 * The server as it may stand in a link, or null when any part of it could be a secret. Values in
 * variables and headers never go in, only the names of variables they're read from.
 */
export function inLink(s: McpServer): Record<string, string> | null {
  const named = (v: string) => /^(?:Bearer )?\$\{[A-Za-z_]\w*\}$/.test(v);
  const values = (s.remote ? s.headers : s.env).filter(([k, v]) => k.trim() || v.trim());
  if (!values.every(([, v]) => named(v))) return null;
  const extra = values.length ? { [s.remote ? "headers" : "env"]: values.map(([k, v]) => `${k.trim()}=${v}`).join("\n") } : {};
  if (s.remote) {
    let url: URL;
    try {
      url = new URL(s.url);
    } catch {
      return null;
    }
    if (url.username || url.password || url.hash || keyish(s.url) || [...url.searchParams.keys()].some((k) => SECRET.test(k))) return null;
    return { name: s.name, url: s.url, ...extra };
  }
  // An address with a password in it, NAME=value, or a switch such as --api-key with what follows it.
  if ([s.command, ...s.args].some((a) => /:\/\/[^/\s]*@/.test(a) || a.includes("=") || SECRET.test(a) || keyish(a))) return null;
  return { name: s.name, command: joinArgs([s.command, ...s.args]), ...extra };
}

/** What `inLink` wrote. A link is anybody's, so the page says so. */
export function fromLink(was: URLSearchParams): McpServer | null {
  const name = (was.get("name") ?? "").slice(0, 80);
  const pairsIn = (k: string) => (was.get(k) ?? "").slice(0, 2000).split("\n").flatMap((l): [string, string][] => (l.includes("=") ? [[l.slice(0, l.indexOf("=")), l.slice(l.indexOf("=") + 1)]] : []));
  const url = was.get("url")?.slice(0, 1000);
  if (url && /^https?:\/\//i.test(url)) return { name, remote: true, url, headers: pairsIn("headers"), command: "", args: [], env: [] };
  const [command, ...args] = splitArgs((was.get("command") ?? "").slice(0, 2000));
  return command ? { name, remote: false, url: "", headers: [], command, args, env: pairsIn("env") } : null;
}
