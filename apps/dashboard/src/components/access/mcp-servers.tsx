import { Check, ChevronRight, Info, Server, X } from "lucide-react";
import { Suspense, useEffect, useRef, useState } from "react";
import {
  authorizeHref,
  browser,
  connectLanding,
  gatewayApi,
  landingNotice,
  registryUrl,
  withoutLanding,
  type ConnectOutcome,
  type OfferedItem,
  type OfferedTool,
  type Upstream,
} from "@/lib/mcp-gateway-api";
import { workspaceApi, type WorkspaceProject } from "@/lib/workspace-api";
import { manages } from "@/lib/workspace-members";
import { confirmAction } from "../confirm-dialog";
import { leaving } from "../resource/mcp_upstream/words";
import { btn, CopyButton, ErrorNote, Panel, useCopy } from "../ui";
import type { UpstreamHome } from "./mcp-upstream-admin";
import { onDemand, useWarm } from "../on-demand";

// Registering a server and reviewing one (and a server's tools) open on a click: their code loads
// once the page is idle or when first opened, not with the page.
const RegisterUpstream = onDemand(() => import("./mcp-upstream-admin").then((m) => m.RegisterUpstream));
const UpstreamReview = onDemand(() => import("./mcp-upstream-admin").then((m) => m.UpstreamReview));
const ActionChip = onDemand(() => import("./mcp-upstream-admin").then((m) => m.ActionChip));
const ADMIN = [RegisterUpstream, UpstreamReview, ActionChip];
import { relative, Unread, usePoll } from "./shell";
import { ifMine } from "./use-access";

/**
 * The MCP servers roll fronts (docs/mcp.md, "Gateway"). Everyone signed in sees the ones they
 * reach, connects their own account to one that takes a sign-in, and reads which tools it gives
 * their agents; the operator, and a project's admins for its servers, also register servers and
 * review what each lists. Hidden while the list doesn't answer (a roll code token, or a rolld
 * without the gateway). `?mcp=<id>` opens that server (a project's canvas links here).
 */
export function McpServers({ admin }: { admin: boolean }) {
  useWarm(ADMIN, true);
  const { data: upstreams, error: unread, refresh } = usePoll(() => ifMine(gatewayApi.upstreams), 15_000);
  const [landing, setLanding] = useState<{ outcome: ConnectOutcome; upstream: string | null } | null>(null);
  const [open, setOpen] = useState<string | null>(null);
  const [focus, setFocus] = useState(false);
  const [adding, setAdding] = useState(false);
  const section = useRef<HTMLDivElement>(null);
  // The caller's projects: their names, and the ones they manage (an admin there registers and
  // reviews its servers). rolld decides anyway; this only shows what it would allow.
  const [projects, setProjects] = useState<WorkspaceProject[]>([]);
  useEffect(() => {
    workspaceApi.projects().then(setProjects, () => {});
  }, []);
  const names = new Map(projects.map((p) => [p.id, p.name]));
  const managed = new Set(projects.filter((p) => manages(p.role)).map((p) => p.id));
  const mayManage = (u: Upstream) => admin || (!!u.project && managed.has(u.project));
  const homes: UpstreamHome[] = [...(admin ? [{ id: null, name: "The whole deployment" }] : []), ...projects.filter((p) => managed.has(p.id)).map((p) => ({ id: p.id, name: p.name }))];
  const registers = admin || homes.length > 0;

  // A sign-in's way back: say how it went once, and take it out of the address (a reload, or a
  // copied link, shouldn't say it again). A server asked for by id opens, once, the same way.
  useEffect(() => {
    const l = connectLanding(window.location.search);
    const q = new URLSearchParams(window.location.search);
    const asked = q.get("mcp");
    if (!l && !asked) return;
    if (l) setLanding(l);
    if (asked) {
      setOpen(asked);
      setFocus(true);
      q.delete("mcp");
    }
    window.history.replaceState(window.history.state, "", `${window.location.pathname}${withoutLanding(q.toString() ? `?${q}` : "")}${window.location.hash}`);
  }, []);
  // Back where they pressed Connect, or at the server they asked for, once the panel is there.
  const shown = upstreams !== null;
  useEffect(() => {
    if ((landing || focus) && shown) section.current?.scrollIntoView({ block: focus ? "start" : "center" });
  }, [landing, focus, shown]);

  if (!upstreams) return <Unread reads={[{ what: "the MCP servers", error: unread, refresh }]} />;
  // Nothing to connect to and nothing to say: a person who registers none sees no empty panel.
  if (upstreams.length === 0 && !registers && !landing) return null;
  const notice = landing && landingNotice(landing);
  return (
    <div ref={section} id="mcp-servers">
      <Panel
        title="MCP servers"
        aside={
          <span className="flex items-center gap-3">
            {upstreams.length > 0 && <span className="font-mono text-[12px] text-subtle">{upstreams.length}</span>}
            {registers && !adding && (
              <button onClick={() => setAdding(true)} className={btn}>
                Add a server
              </button>
            )}
          </span>
        }
      >
        <p className="border-b border-line px-5 py-2.5 text-[12px] text-muted">
          Other MCP servers behind roll&apos;s. Their tools are listed to your agents beside roll&apos;s own, named after the server, and
          every call goes through your tokens&apos; rules, approvals and the audit log.
        </p>
        {upstreams.length > 0 && <RegistryUrl />}
        {notice && (
          <p role="status" className="rise flex items-start gap-2 border-b border-line px-5 py-3 text-[13px]">
            {notice.ok ? <Check className="mt-0.5 size-4 shrink-0 text-ok" strokeWidth={1.5} /> : <Info className="mt-0.5 size-4 shrink-0 text-muted" strokeWidth={1.5} />}
            <span className={`min-w-0 flex-1 ${notice.ok ? "text-fg" : "text-muted"}`}>{notice.text}</span>
            <button onClick={() => setLanding(null)} className="min-h-6 min-w-6 p-0.5 text-subtle hover:text-fg" aria-label="Dismiss">
              <X className="size-3.5" strokeWidth={1.5} />
            </button>
          </p>
        )}
        {adding && (
          <Suspense fallback={null}>
            <RegisterUpstream
              homes={homes}
              onCancel={() => setAdding(false)}
              onMade={async (made) => {
                setAdding(false);
                await refresh();
                // Nothing is offered before a review: open it.
                setOpen(made.id);
              }}
            />
          </Suspense>
        )}
        {upstreams.length === 0 && !adding && (
          <div className="flex items-center gap-3 px-5 py-4 text-[12px] text-subtle">
            <Server className="size-4 shrink-0" strokeWidth={1.5} />
            None yet. Add a server, then review what it lists: an agent is offered only the tools you pinned.
          </div>
        )}
        <ul className="divide-y divide-line">
          {upstreams.map((u) => (
            <UpstreamRow key={u.id} u={u} project={u.project ? (names.get(u.project) ?? u.project) : null} admin={mayManage(u)} open={open === u.id} onToggle={() => setOpen((o) => (o === u.id ? null : u.id))} refresh={refresh} onGone={() => setOpen(null)} />
          ))}
        </ul>
      </Panel>
    </div>
  );
}

/** Where a person's clients read the servers they reach as an MCP Registry, with their roll token. */
function RegistryUrl() {
  const { copied, copy } = useCopy();
  const url = registryUrl();
  return (
    <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5 border-b border-line px-5 py-2.5 text-[12px]">
      <span className="text-muted">MCP registry for clients that sign in with a roll token</span>
      <span className="flex min-w-0 items-center gap-1 rounded-lg border border-line-2 bg-raised px-2 py-1">
        <code title={url} className="truncate font-mono text-[12px] text-muted">
          {url}
        </code>
        <CopyButton id="registry" text={url} copied={copied} onCopy={copy} />
      </span>
      <span className="basis-full text-subtle">
        Copilot and VS Code read a registry without signing in, so for them use the allowlist <code className="font-mono">roll mcp policy export</code> writes.
      </span>
    </div>
  );
}

function UpstreamRow({
  u,
  project,
  admin,
  open,
  onToggle,
  refresh,
  onGone,
}: {
  u: Upstream;
  /** The project it's at home in, by name: its members reach it by role. `null`: the deployment's. */
  project: string | null;
  admin: boolean;
  open: boolean;
  onToggle: () => void;
  refresh: () => Promise<void>;
  onGone: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const run = async (f: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await f();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  const connect = () =>
    run(async () => {
      const { authorize_url } = await gatewayApi.connect(u.id, window.location.pathname);
      const href = authorizeHref(authorize_url);
      if (!href) throw new Error(`${u.name}'s sign-in page isn't a web address, so roll didn't open it.`);
      browser.leave(href);
    });
  const disconnect = async () => {
    if (!(await confirmAction(leaving(u.name), { action: "Sign out", danger: false }))) return;
    await run(async () => {
      await gatewayApi.disconnect(u.id);
      await refresh();
    });
  };
  const conn = u.connection;
  return (
    <li>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-2 px-5 py-3">
        <button onClick={onToggle} aria-expanded={open} className="flex max-w-full min-w-0 items-center gap-2 text-left">
          <ChevronRight className={`size-3.5 shrink-0 text-subtle transition-transform duration-150 motion-reduce:transition-none ${open ? "rotate-90" : ""}`} strokeWidth={1.5} />
          <span className="min-w-0 font-mono text-[13px] font-medium wrap-anywhere">{u.name}</span>
        </button>
        <span className="min-w-0 truncate font-mono text-[12px] text-subtle">{u.origin}</span>
        <span className="font-mono text-[12px] text-subtle">{offering(u)}</span>
        {project && u.project && (
          <a href={`/dashboard/projects/${encodeURIComponent(u.project)}`} className="inline-flex items-center min-h-6 rounded border border-line px-1.5 py-0.5 text-[12.5px] text-muted hover:text-fg" title="Its project's members reach it as their roles there allow">
            {project}
          </a>
        )}
        <span className="ml-auto flex flex-wrap items-center gap-3 text-[12px]">
          {u.auth === "shared" ? (
            <span className="text-muted">{u.project ? "the project's credential" : "the operator's credential"}</span>
          ) : conn === undefined ? (
            <span className="text-muted">takes each person&apos;s sign-in: sign in to roll as yourself to connect</span>
          ) : conn === null ? (
            <>
              <span className="text-subtle" title={u.oauth?.ema ? "Signed in to roll through your organisation's single sign-on, you get your token here at your agent's first call" : undefined}>
                {u.oauth?.ema ? "Not connected (your organisation's sign-in may connect you)" : "Not connected"}
              </span>
              <button onClick={() => void connect()} disabled={busy} className={btn}>
                {busy ? <span className="shimmer">Opening…</span> : "Connect"}
              </button>
            </>
          ) : conn.state === "connected" ? (
            <>
              <span className="flex items-center gap-1.5 text-fg" title={`${conn.via === "ema" ? "through your organisation's sign-in" : "connected"} ${relative(conn.connected_at)}`}>
                <span className="size-1.5 rounded-full bg-ok" aria-hidden />
                Connected
              </span>
              <button onClick={() => void disconnect()} disabled={busy} className={btn}>
                Disconnect
              </button>
            </>
          ) : (
            <>
              <span className="text-fg">{conn.state === "step_up" ? "Needs more access" : "Needs you to connect again"}</span>
              <button onClick={() => void connect()} disabled={busy} className={btn}>
                {busy ? <span className="shimmer">Opening…</span> : conn.state === "step_up" ? "Connect again" : "Reconnect"}
              </button>
              <button onClick={() => void disconnect()} disabled={busy} className={btn}>
                Disconnect
              </button>
            </>
          )}
        </span>
        {conn?.state === "reconnect" && conn.why && <p className="basis-full pl-5.5 text-[12px] text-muted">{conn.why}</p>}
        {conn?.state === "step_up" && conn.wanted_scopes && (
          <p className="basis-full pl-5.5 text-[12px] text-muted">
            {u.name} asked for more than you approved. Connecting again asks for these scopes, as {u.name} wrote them (its words, not roll's): <span className="font-mono break-all">{conn.wanted_scopes}</span>. Until then, what you approved still works.
          </p>
        )}
        {error && (
          <div className="basis-full">
            <ErrorNote error={error} />
          </div>
        )}
      </div>
      {open && <Suspense fallback={null}>{admin ? <UpstreamReview upstream={u} refresh={refresh} onGone={onGone} /> : <OfferedTools u={u} />}</Suspense>}
    </li>
  );
}

/** How much of a server is pinned: "3 tools", "3 tools · 1 prompt", or "not reviewed". */
function offering(u: Upstream): string {
  const said = (
    [
      [u.tools.length, "tool"],
      [u.prompts?.length ?? 0, "prompt"],
      [u.resources?.length ?? 0, "resource"],
    ] as const
  )
    .filter(([n]) => n > 0)
    .map(([n, word]) => `${n} ${word}${n === 1 ? "" : "s"}`);
  return said.length ? said.join(" · ") : "not reviewed";
}

/** What a server gives a person's agent: its pinned tools, as they're listed, each with its action, and its prompts and resources. */
function OfferedTools({ u }: { u: Upstream }) {
  const prompts = u.prompts ?? [];
  const resources = u.resources ?? [];
  return (
    <div className="border-t border-line bg-panel-2 px-5 py-3 text-[12px]">
      {u.tools.length + prompts.length + resources.length === 0 ? (
        <p className="text-subtle">Nothing yet: an admin reviews what this server lists before any of it is offered.</p>
      ) : (
        <>
          <p className="mb-2 text-muted">
            {u.auth === "oauth"
              ? "Listed to your agents while you're connected, and run there as you:"
              : u.project
                ? "Listed to the project's members' agents as their roles allow, with the project's credential:"
                : "Listed to the operator's tokens, with the operator's credential:"}
          </p>
          {u.tools.length > 0 && <ToolList tools={u.tools} />}
          <ItemList label="Prompts" items={prompts} />
          <ItemList label="Resources" items={resources} />
        </>
      )}
    </div>
  );
}

function ItemList({ label, items }: { label: string; items: OfferedItem[] }) {
  if (items.length === 0) return null;
  return (
    <div className="mt-3 space-y-1.5">
      <h4 className="text-[12px] text-subtle">{label}</h4>
      <ul className="grid gap-x-6 gap-y-1.5 sm:grid-cols-2">
        {items.map((i) => (
          <li key={i.name} className="min-w-0 truncate font-mono">
            {i.listed_as}
          </li>
        ))}
      </ul>
    </div>
  );
}

function ToolList({ tools }: { tools: OfferedTool[] }) {
  return (
    <ul className="grid gap-x-6 gap-y-1.5 sm:grid-cols-2">
      {tools.map((t) => (
        <li key={t.name} className="flex min-w-0 items-center gap-2">
          <span className="min-w-0 truncate font-mono">{t.listed_as}</span>
          <ActionChip action={t.action} />
        </li>
      ))}
    </ul>
  );
}
