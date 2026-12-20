import { useEffect, useState } from "react";
import { codeShell } from "@/lib/code-shell";
import { apiHost, loadError, STUCK_MS } from "@/lib/agents-load";
import { getToken, subscribeToken } from "@/lib/code-token";
import { signedInHandle } from "@/lib/accounts-session";
import { clientFor, DEMO_OWNER, type AgentsClient } from "@/lib/agents-client";
import { httpServices, type AgentsServices } from "@/lib/agents-services";

const LAST_OWNER = "roll:agents:owner";
/** The owner a person picked themselves (`chooseOwner`), as opposed to the one shown by default. */
const PICKED = "roll:agents:owner-picked";

/**
 * The demo's in-memory owner, shared by its client and its services (loaded only when asked for).
 * `?demo=empty` starts it with no machines, to see the empty canvas; `?demo=busy` gives one
 * project 30 more threads, to see the canvas at scale.
 */
let demo: Promise<{ client: AgentsClient; services: AgentsServices }> | null = null;

function loadDemo() {
  demo ??= import("@/lib/agents-demo").then(({ DemoOwner }) => {
    const params = new URLSearchParams(window.location.search);
    const variant = params.get("demo");
    // `?demo=1000`: that many more threads (at most 5000), to see the list and the board at scale.
    const many = Math.min(5000, Math.max(0, Number(variant) || 0));
    // `&still`: no new runs once the first ones end (frozen data, for the canvas checker's shots).
    const still = params.has("still");
    const owner = new DemoOwner(1, !still, variant === "empty", variant === "busy", many, still);
    return { client: clientFor(DEMO_OWNER, () => owner), services: owner.services() };
  });
  return demo;
}

/** Who the dashboard shows: an owner, or what's missing before there is one. */
type Resolved = { owner: string; admin: boolean } | { need: "sign-in" | "owner"; admin: boolean };

/** Which owner's agents to show: the signed-in owner, else the last one used here, else the first the server lists (admin and open servers). */
async function resolveOwner(): Promise<Resolved> {
  const { auth } = await codeShell.info();
  const admin = auth?.caller.kind === "admin";
  if (auth?.caller.kind === "owner" && auth.caller.owner) return { owner: auth.caller.owner, admin };
  // Signed out on a server that wants tokens: asking for anything would pop the sign-in on every page.
  if (auth?.required && !admin) return { need: "sign-in", admin };
  const owners = await codeShell.owners();
  const last = localStorage.getItem(LAST_OWNER);
  // A signed-in admin lists every owner: their own, unless they picked another ("Work as"), never
  // the first person's on the list (which was kept as if picked, before PICKED).
  const own = admin ? await signedInHandle().catch(() => null) : null;
  const mine = own && owners.some((o) => o.name === own) ? own : null;
  const picked = last && owners.some((o) => o.name === last) && (!mine || localStorage.getItem(PICKED) === last) ? last : null;
  const owner = picked ?? mine ?? owners[0]?.name;
  return owner ? { owner, admin } : { need: "owner", admin };
}

// One resolution for every caller (the header's owner and the agents), until the token or the chosen owner changes.
let resolving: { key: string; p: Promise<Resolved> } | null = null;
function resolved(): Promise<Resolved> {
  const key = `${getToken() ?? ""}|${localStorage.getItem(LAST_OWNER) ?? ""}`;
  if (resolving?.key !== key) {
    const p = resolveOwner();
    resolving = { key, p };
    // A failure (the server was down) is asked again next time.
    p.catch(() => resolving?.p === p && (resolving = null));
  }
  return resolving.p;
}

/** The owner the dashboard shows now (`null`: none yet, or signed out). */
export function shownOwner(): Promise<string | null> {
  return resolved().then(
    (r) => ("owner" in r ? r.owner : null),
    () => null,
  );
}

const CHOSEN = "roll:agents:owner-chosen";

/** Show `owner` from now on (an admin's pick, a new owner): the agents and the header follow. */
export function chooseOwner(owner: string) {
  localStorage.setItem(LAST_OWNER, owner);
  localStorage.setItem(PICKED, owner);
  resolving = null;
  window.dispatchEvent(new Event(CHOSEN));
}

function useResolveVersion() {
  const [version, setVersion] = useState(0);
  useEffect(() => {
    const bump = () => setVersion((n) => n + 1);
    const off = subscribeToken(bump);
    window.addEventListener(CHOSEN, bump);
    return () => {
      off();
      window.removeEventListener(CHOSEN, bump);
    };
  }, []);
  return version;
}

/** The owner the dashboard shows (`null` while signed out or before there's one; `undefined` while asking). */
export function useShownOwner(): { owner: string | null; admin: boolean } | undefined {
  const version = useResolveVersion();
  const [shown, setShown] = useState<{ owner: string | null; admin: boolean } | undefined>(undefined);
  useEffect(() => {
    let live = true;
    resolved().then(
      (r) => live && setShown({ owner: "owner" in r ? r.owner : null, admin: r.admin }),
      () => live && setShown(undefined),
    );
    return () => {
      live = false;
    };
  }, [version]);
  return shown;
}

export interface AgentsConnection {
  client: AgentsClient | null;
  services: AgentsServices | null;
  /** Why there's no client (signed out, no owner yet, the server is down). */
  error: string | null;
  /** What would give it one: signing in, or an owner to work as (none exists yet). */
  need?: "sign-in" | "owner";
  /** Signed in as admin: any owner can be shown (the owner switcher). */
  admin?: boolean;
  /** The lookup failed or hasn't answered: ask again (the note's Retry). */
  retry?: () => void;
}

let http: AgentsServices | null = null;

/** The client for the agents surface and the header: the demo, `owner`, or whoever is signed in (again after a sign-in). */
export function useAgentsConnection({ owner: param, demo: isDemo = false }: { owner?: string; demo?: boolean }): AgentsConnection {
  const [conn, setConn] = useState<AgentsConnection>({ client: null, services: null, error: null });
  const token = useResolveVersion();
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    let live = true;
    let settled = false;
    const retry = () => {
      resolving = null;
      setConn({ client: null, services: null, error: null });
      setAttempt((n) => n + 1);
    };
    // A lookup that never answers (a hung request, a captive network) says so instead of spinning.
    const stuck =
      isDemo || param
        ? null
        : setTimeout(() => {
            if (live && !settled) setConn({ client: null, services: null, error: `Still waiting for roll's API at ${apiHost()} to answer. The network may be down, or the server.`, retry });
          }, STUCK_MS);
    (async () => {
      try {
        if (isDemo) {
          const d = await loadDemo();
          if (live) setConn({ ...d, error: null });
          return;
        }
        const r: Resolved = param ? { owner: param, admin: false } : await resolved();
        settled = true;
        if (!live) return;
        if (!("owner" in r))
          return setConn({
            client: null,
            services: null,
            need: r.need,
            error: r.need === "sign-in" ? "Sign in to roll code to see your agents." : "There's no owner on this roll yet. Agents, machines and repos belong to one: you, or a team.",
          });
        const o = r.owner;
        localStorage.setItem(LAST_OWNER, o);
        setConn({ client: clientFor(o), services: (http ??= httpServices()), error: null, admin: r.admin });
      } catch (e) {
        settled = true;
        if (live) setConn({ client: null, services: null, ...loadError(e), retry });
      }
    })();
    return () => {
      live = false;
      if (stuck) clearTimeout(stuck);
    };
  }, [param, isDemo, token, attempt]);
  return conn;
}

/** `?demo` on the page's URL (read once, in the browser). */
export function useDemoParam(): boolean {
  const [d, setD] = useState(false);
  useEffect(() => setD(new URLSearchParams(window.location.search).has("demo")), []);
  return d;
}
