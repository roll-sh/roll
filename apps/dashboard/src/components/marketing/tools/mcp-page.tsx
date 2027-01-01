import { Braces } from "lucide-react";
import { useEffect, useMemo, useState, type ComponentType } from "react";
import { ClaudeLogo, CursorLogo, OpenAILogo } from "@/components/agents/provider-marks";
import { MCP_URL } from "@/lib/marketing";
import { clientOf, CLIENTS, fromLink, inLink, joinArgs, pathOn, readConfig, splitArgs, writeFor, type ClientId, type McpServer, type Os } from "@/lib/tools/mcp";
import { words } from "@/lib/tools/words/mcp-config";
import { WRAP } from "../layout";
import { FOCUS } from "../nav-panels";
import { useHash } from "./hash";
import { Asked, Copy, Editor, Line, Mistakes, Pick, Read, ToolPage } from "./kit";
import "./mcp.css";

const LOGO: Partial<Record<ClientId, ComponentType<{ className?: string }>>> = { "claude-code": ClaudeLogo, "claude-desktop": ClaudeLogo, cursor: CursorLogo, codex: OpenAILogo };
const SYSTEMS: readonly (readonly [Os, string])[] = [["mac", "Mac"], ["windows", "Windows"], ["linux", "Linux"]];
const START: McpServer = { name: "roll", remote: true, url: MCP_URL, headers: [], command: "", args: [], env: [] };
const LOCAL: McpServer = { name: "filesystem", remote: false, url: "", headers: [], command: "npx", args: ["-y", "@modelcontextprotocol/server-filesystem", "/Users/you/projects"], env: [] };

/** A client as a socket in a strip, with the plug in the one that's picked. */
function Strip({ at, pick }: { at: ClientId; pick: (id: ClientId) => void }) {
  return (
    <div role="group" aria-label="Which client it’s for" className="tl-strip">
      {CLIENTS.map((c) => {
        const Logo = LOGO[c.id];
        return (
          <button key={c.id} type="button" aria-pressed={c.id === at} onClick={() => pick(c.id)} className={FOCUS}>
            <span aria-hidden className="tl-socket"><i />{c.id === at && <span className="tl-plug">{Logo ? <Logo className={`size-6 ${c.id.startsWith("claude") ? "text-(--logo-claude)" : ""}`} /> : <Braces size={22} strokeWidth={1.5} />}</span>}</span>
            {c.name}
          </button>
        );
      })}
    </div>
  );
}

function Pairs({ name, hint, of, set }: { name: string; hint: [string, string]; of: [string, string][]; set: (to: [string, string][]) => void }) {
  return (
    <div>
      {of.length > 0 && <p className="mb-1.5 text-[12.5px] text-muted">{name}s</p>}
      {of.map(([k, v], i) => (
        <div key={i} className="tl-pair">
          <input aria-label={`${name}, name`} value={k} placeholder={hint[0]} onChange={(e) => set(of.map((p, n) => (n === i ? [e.target.value, p[1]] : p)))} spellCheck={false} autoCapitalize="off" autoComplete="off" />
          <input aria-label={`${name}, value`} value={v} placeholder={hint[1]} onChange={(e) => set(of.map((p, n) => (n === i ? [p[0], e.target.value] : p)))} spellCheck={false} autoCapitalize="off" autoComplete="off" />
          <button type="button" aria-label={`Remove ${k || name}`} onClick={() => set(of.filter((_, n) => n !== i))} className={`rounded-md text-subtle hover:text-fg ${FOCUS}`}>×</button>
        </div>
      ))}
      <button type="button" onClick={() => set([...of, ["", ""]])} className={`rounded text-[13px] text-accent hover:underline ${FOCUS}`}>Add a {name.toLowerCase()}</button>
    </div>
  );
}

export function McpPage() {
  const [server, setServer] = useState<McpServer>(START);
  const [args, setArgs] = useState("");
  const [id, setId] = useState<ClientId>("claude-code");
  const [os, setOs] = useState<Os>("mac");
  const [from, setFrom] = useState<"form" | "paste">("form");
  const [pasted, setPasted] = useState("");
  const [sent, setSent] = useState(false);
  useEffect(() => {
    const here = document.documentElement.dataset.os;
    if (here === "win" || here === "linux") setOs(here === "win" ? "windows" : "linux");
  }, []);

  const put = (s: McpServer) => {
    setServer(s);
    setArgs(joinArgs([s.command, ...s.args].filter(Boolean)));
  };
  const link = inLink(server);
  useHash({ client: id, ...link }, (was) => {
    const c = CLIENTS.find((x) => x.id === was.get("client"));
    if (c) setId(c.id);
    const s = fromLink(was);
    if (!s) return;
    put(s);
    setSent(s.url !== START.url);
  });

  const read = useMemo(() => (pasted.trim() ? readConfig(pasted) : null), [pasted]);
  const client = clientOf(id);
  const written = useMemo(() => writeFor(id, server), [id, server]);
  const change = (to: Partial<McpServer>) => setServer({ ...server, ...to });
  const secret = [...server.headers, ...server.env].some(([, v]) => v.trim() && !/\$\{\w+\}/.test(v));

  return (
    <ToolPage slug="mcp-config" words={words} hue="var(--kind-nosql-mark)">
      <div className={`${WRAP} pt-7 sm:pt-9`}><Strip at={id} pick={setId} /></div>
      <div className={`${WRAP} tl-mcp`}>
        <div className="min-w-0 space-y-5">
          <Pick label="Where the server comes from" of={[["form", "Type it in"], ["paste", "Paste a config"]]} at={from} pick={setFrom} className="-ml-2" />
          {from === "paste" && (
            <div>
              <Editor label="A config from any client" value={pasted} least={8} hint={'{\n  "mcpServers": {\n    …'} set={(t) => {
                setPasted(t);
                const r = readConfig(t);
                if ("servers" in r && r.servers[0]) {
                  put(r.servers[0]);
                  setSent(false);
                }
              }} className="tl-mcp-paste" />
              <div aria-live="polite" className="mt-2.5 text-[13.5px] text-muted">
                {!read ? "JSON or TOML, from any of the clients above. Comments are fine." : "error" in read ? <span className="text-danger">{read.error}</span> : <>Read as {read.from}.{read.servers.length > 1 && " Which one?"}</>}
                {read && "servers" in read && read.servers.length > 1 && <Pick label="Server" of={read.servers.map((s, i) => [String(i), s.name] as const)} at={String(read.servers.findIndex((s) => s.name === server.name))} pick={(i) => put(read.servers[Number(i)]!)} className="mt-1.5 -ml-2" />}
              </div>
            </div>
          )}
          {from === "form" && (
            <>
              <Pick label="Where it runs" of={[["remote", "At an address"], ["local", "On this computer"]]} at={server.remote ? "remote" : "local"} pick={(k) => put(k === "remote" ? (server.url ? { ...server, remote: true } : START) : server.command ? { ...server, remote: false } : LOCAL)} className="-ml-2" />
              <Line label="Name" value={server.name} set={(name) => change({ name })} mono />
              {server.remote ? <Line label="Address" value={server.url} set={(url) => change({ url: url.trim() })} hint="https://…/mcp" mono /> : (
                <Line label="Command" value={args} hint="npx -y a-server" mono set={(line) => {
                  setArgs(line);
                  const [command = "", ...rest] = splitArgs(line);
                  change({ command, args: rest });
                }} />
              )}
              {server.remote ? <Pairs name="Header" hint={["Authorization", "Bearer ${TOKEN}"]} of={server.headers} set={(headers) => change({ headers })} /> : <Pairs name="Variable" hint={["API_KEY", "${API_KEY}"]} of={server.env} set={(env) => change({ env })} />}
            </>
          )}
          <div className="space-y-2 text-[13.5px] leading-relaxed text-muted">
            {sent && <p className="tl-note">This server came with the link you opened. Only add it if you trust who sent it to you.</p>}
            {secret && <p>A value you type stays on this page. In a file you share, write {"${NAME}"} and keep the value in your environment.</p>}
          </div>
        </div>

        <div className="min-w-0">
          <div className="flex flex-wrap items-center justify-between gap-x-6 gap-y-2">
            <h2 className="text-[clamp(1.35rem,4.5vw,1.75rem)] leading-tight font-semibold tracking-[-0.035em]">{client.name}</h2>
            {written.config && client.places.some((p) => typeof p.path !== "string") && <Pick label="Your system" of={SYSTEMS} at={os} pick={setOs} />}
          </div>
          {written.command && (
            <div className="mt-4">
              <p className="mb-1.5 text-[13.5px] text-muted">In a terminal, and it’s done</p>
              <div className="tl-mcp-line"><code>{written.command}</code><Copy text={written.command} /></div>
            </div>
          )}
          {written.config && (
            <div className="mt-5">
              <p className="mb-1.5 text-[13.5px] text-muted">{written.command ? "Or in a file" : "In a file"}</p>
              <div className="tl-mcp-file">
                <ul>{client.places.map((p) => <li key={p.for}><code>{pathOn(p, os)}</code><span>{p.for}</span></li>)}</ul>
                <pre tabIndex={0} aria-label={`The config for ${client.name}`} className="tl-file">{written.config}</pre>
                <Copy text={written.config} className="tl-mcp-copy" />
              </div>
            </div>
          )}
          {written.steps && <ol className="tl-mcp-steps">{written.steps.map((s) => <li key={s}>{s}</li>)}</ol>}
          <div className="mt-4 space-y-2.5 text-[14px] leading-relaxed text-muted">
            {written.notes.map((n) => <p key={n} className="tl-note">{n}</p>)}
            {written.config && <p><b className="font-medium text-fg">Then.</b> {client.then}</p>}
          </div>
          {link ? <Copy label="Copy a link to this" text={() => window.location.href} className="mt-5" /> : <p className="mt-5 text-[13px] text-subtle">There’s no link to share for this one, because something in it may be a secret.</p>}
        </div>
      </div>

      <div className="border-t border-line">
        <Read words={words} look="under" />
        <Mistakes words={words} look="side" />
        <Asked words={words} look="beside" />
      </div>
    </ToolPage>
  );
}
