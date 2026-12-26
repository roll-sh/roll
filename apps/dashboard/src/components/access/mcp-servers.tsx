import { useNavigate } from "@tanstack/react-router";
import { Check, Info, Server, X } from "lucide-react";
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
  type Upstream,
} from "@/lib/mcp-gateway-api";
import { mcpLogo } from "@/lib/mcp-logo";
import { workspaceApi, type WorkspaceProject } from "@/lib/workspace-api";
import { manages } from "@/lib/workspace-members";
import { keepUp } from "@/lib/workspace-store";
import { confirmAction } from "../confirm-dialog";
import { Link } from "../link";
import { openHref } from "../resource/address";
import { Face } from "../resource/face";
import { leaving } from "../resource/mcp_upstream/words";
import { btn, CopyButton, ErrorNote, Panel, useCopy } from "../ui";
import type { UpstreamHome } from "./mcp-upstream-admin";
import { onDemand, useWarm } from "../on-demand";

// Registering a server opens on a click: its code loads once the page is idle or when first opened,
// not with the page.
const RegisterUpstream = onDemand(() => import("./mcp-upstream-admin").then((m) => m.RegisterUpstream));
const ADMIN = [RegisterUpstream];
import { relative, Unread, usePoll } from "./shell";
import { ifMine } from "./use-access";

/**
 * The MCP servers roll fronts (docs/mcp.md, "Gateway"). Everyone signed in sees the ones they
 * reach and connects their own account to one that takes a sign-in; the operator, and a project's
 * admins for its servers, also register servers. A server's name leads to its page, where its tools
 * are and an admin reviews them. Hidden while the list doesn't answer (a roll code token, or a rolld
 * without the gateway).
 */
export function McpServers({ admin }: { admin: boolean }) {
  useWarm(ADMIN, true);
  const { data: upstreams, error: unread, refresh } = usePoll(() => ifMine(gatewayApi.upstreams), 15_000);
  const [landing, setLanding] = useState<{ outcome: ConnectOutcome; upstream: string | null } | null>(null);
  const [adding, setAdding] = useState(false);
  const section = useRef<HTMLDivElement>(null);
  const navigate = useNavigate();
  // The caller's projects: their names, and the ones they manage (an admin there registers its
  // servers). rolld decides anyway; this only shows what it would allow.
  const [projects, setProjects] = useState<WorkspaceProject[]>([]);
  useEffect(() => {
    workspaceApi.projects().then(setProjects, () => {});
  }, []);
  const names = new Map(projects.map((p) => [p.id, p.name]));
  const managed = new Set(projects.filter((p) => manages(p.role)).map((p) => p.id));
  const homes: UpstreamHome[] = [...(admin ? [{ id: null, name: "The whole deployment" }] : []), ...projects.filter((p) => managed.has(p.id)).map((p) => ({ id: p.id, name: p.name }))];
  const registers = admin || homes.length > 0;

  // A sign-in's way back: say how it went once, and take it out of the address (a reload, or a
  // copied link, shouldn't say it again).
  useEffect(() => {
    // The address roll's MCP registry gives a server: it has a page.
    const asked = new URLSearchParams(window.location.search).get("mcp");
    if (asked) return void navigate({ href: openHref(`mcp_upstream:${asked}`), replace: true });
    const l = connectLanding(window.location.search);
    if (!l) return;
    setLanding(l);
    window.history.replaceState(window.history.state, "", `${window.location.pathname}${withoutLanding(window.location.search)}${window.location.hash}`);
  }, [navigate]);
  // Back where they pressed Connect, once the panel is there.
  const shown = upstreams !== null;
  useEffect(() => {
    if (landing && shown) section.current?.scrollIntoView({ block: "center" });
  }, [landing, shown]);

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
              // Nothing is offered before a review, which is on its page. That page finds it once the workspace knows it.
              onMade={async (made) => {
                await keepUp();
                await navigate({ href: openHref(`mcp_upstream:${made.id}`) });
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
            <UpstreamRow key={u.id} u={u} project={u.project ? (names.get(u.project) ?? u.project) : null} refresh={refresh} />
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
  refresh,
}: {
  u: Upstream;
  /** The project it's at home in, by name: its members reach it by role. `null`: the deployment's. */
  project: string | null;
  refresh: () => Promise<void>;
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
        <Face kind="mcp_upstream" logo={mcpLogo(u.origin)} size={18} />
        <Link href={openHref(`mcp_upstream:${u.id}`)} className="inline-flex min-h-6 min-w-0 items-center truncate font-mono text-[13px] font-medium hover:underline">
          {u.name}
        </Link>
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
