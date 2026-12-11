/**
 * Model access in one click (docs/code/gateway.md, "One click"; `lib/model-access.ts`): the dialog
 * that plays the steps as they happen (a sandbox rented, the gateway started there, every machine
 * on it, new sandboxes joining on their own), then the sign-in on it: the subscriptions its host
 * reports (`GatewayInfo.signins`), or an API key when it reports none. Nothing here holds a key
 * or a sign-in's code: a key is sealed to the host in this browser, a pasted callback address too,
 * and both fields empty before anything is sent.
 *
 * The shared dialog (`ui/dialog.tsx`): it waits while the steps run (Escape, the scrim and ×), and
 * gives focus back after.
 */

import { Check, ClipboardCopy, ExternalLink, KeyRound, LogIn, Sparkles, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { GATEWAY_PORT, reachable, type GatewayAccount, type GatewaySignin, type Machine, type SubscriptionProvider, type UpstreamKind } from "@/lib/agents-api";
import { accessChanged } from "@/lib/agents-access";
import { gatewayOn, joinProviders, joinUrl, KIND_PRESETS, noticeText, reachLine } from "@/lib/agents-gateway";
import { gatewayName, gatewaySigninsOn, hostAccounts, hostProblem, hostSignins, setUpModelAccess, signinName, type AccessDeps, type AccessStep } from "@/lib/model-access";
import { copyPlain } from "@/lib/clipboard";
import { confirmAction } from "@/components/confirm-dialog";
import { field } from "./settings-ui";
import { GatewayNotice } from "./gateway/notice";
import { message, primaryBtn, smallBtn, useGatewayPlan } from "./gateway/shared";
import { cn } from "./ui";
import { Dialog, useKept } from "./ui/dialog";
import { useAgents, useAgentsSnapshot } from "./use-agents";

/** The line beside every "Set up model access": pressing it is reading the notice (`acknowledged_at`). */
export const ONE_CLICK_LINE = "roll rents a small sandbox for it, billed to you. Your machines' AI requests go out from it.";

interface Row {
  key: string;
  words: string;
  state: "busy" | "ok" | "failed" | "skipped";
  detail?: string;
}

/** The steps' rows from what `setUpModelAccess` says. */
function apply(rows: Row[], s: AccessStep): Row[] {
  const settle = (rs: Row[]) => rs.map((r) => (r.state === "busy" ? { ...r, state: "ok" as const } : r));
  const add = (r: Row) => [...settle(rows), r];
  switch (s.step) {
    case "renting":
      return add({ key: "rent", words: `Rent a ${s.size.charAt(0).toUpperCase()}${s.size.slice(1)} sandbox${s.price ? ` (${s.price} while it runs)` : ""}`, state: "busy" });
    case "starting":
      return add({ key: "start", words: `Wait for ${s.name} to start (about a minute)`, state: "busy" });
    case "configuring":
      return add({ key: "configure", words: `Start the gateway on ${s.host}`, state: "busy" });
    case "saving":
      return add({ key: "save", words: "Save it: new sandboxes use it on their own", state: "busy" });
    case "joining":
      return add({ key: `m:${s.machine}`, words: `${s.name} uses it`, state: "busy" });
    case "joined": {
      const key = `m:${s.machine}`;
      const row: Row = { key, words: `${s.name} uses it`, state: s.error ? "failed" : s.skipped ? "skipped" : "ok", ...(s.error || s.skipped ? { detail: s.error ?? s.skipped } : {}) };
      const settled = settle(rows.filter((r) => r.key !== key));
      return [...settled, s.skipped ? { ...row, words: s.name } : row];
    }
    case "done":
      return settle(rows);
  }
}

function Steps({ rows, failed }: { rows: Row[]; failed: string | null }) {
  return (
    <ol className="space-y-1.5" aria-label="Setting up model access">
      {rows.map((r, i) => {
        const broke = failed && i === rows.length - 1 && r.state === "busy";
        return (
          <li key={r.key} className="flex items-start gap-2 text-[12.5px]" aria-current={r.state === "busy" && !broke ? "step" : undefined}>
            <span className="mt-0.5 grid size-4 shrink-0 place-items-center" aria-hidden>
              {broke || r.state === "failed" ? (
                <X className="size-3.5 text-danger" strokeWidth={1.5} />
              ) : r.state === "busy" ? (
                <span className="size-1.5 rounded-full bg-accent motion-safe:animate-pulse" />
              ) : r.state === "skipped" ? (
                <span className="size-1.5 rounded-full bg-subtle/60" />
              ) : (
                <Check className="size-3.5 text-ok" strokeWidth={1.5} />
              )}
            </span>
            <span className="min-w-0">
              <span className={cn(r.state === "busy" && !broke && "shimmer", r.state === "skipped" && "text-muted")}>{r.words}</span>
              {r.detail && <span className={cn("block text-[11.5px]", r.state === "failed" ? "text-danger" : "text-subtle")}>{r.detail}</span>}
            </span>
          </li>
        );
      })}
    </ol>
  );
}

/**
 * "Set up model access": starts as it opens (one click). `host`: a machine the person picked
 * instead of a new sandbox.
 */
export function ModelAccessSetup({ open, onClose, onExited, host: picked }: { open: boolean; onClose: () => void; onExited?: () => void; host?: string }) {
  const { client, services, owner } = useAgents();
  const data = useAgentsSnapshot(client)?.data ?? client.data;
  const [rows, setRows] = useState<Row[]>([]);
  const [state, setState] = useState<"busy" | "signin" | "failed">("busy");
  const [error, setError] = useState<string | null>(null);
  const [hostId, setHostId] = useState<string | null>(picked ?? null);
  // The sandbox this dialog rented: Try again waits for it, never rents a second.
  const [rented, setRented] = useState<string | null>(null);
  // Waiting for the sandbox to start (up to minutes): it can be closed then, and the sandbox stays.
  const [waiting, setWaiting] = useState(false);
  const alive = useRef(true);
  const started = useRef(false);
  const host = hostId ? data.machines.get(hostId)?.value : undefined;

  const run = async (on?: string, again?: string) => {
    const gw = services?.gateway;
    if (!services || !gw) {
      setState("failed");
      setError("This roll server has no gateway.");
      return;
    }
    setRows([]);
    setError(null);
    setState("busy");
    const machines = () => Promise.resolve([...client.data.machines.values()].map((r) => r.value));
    const deps: AccessDeps = {
      list: () => services.sandboxes.list(owner),
      create: (req) => services.sandboxes.create(owner, req),
      machines,
      configure: async (h, settings) => void (await gatewayOn(client, h).configure(settings)),
      getPlan: () => gw.get(owner),
      savePlan: (p) => gw.save(owner, p),
      join: async (m) => {
        const providers = joinProviders(m, new Set());
        await gw.join(owner, { machine: m.id, ...(providers ? { providers } : {}) });
        const member = (await gw.get(owner))?.members?.find((x) => x.machine === m.id);
        if (member?.error) throw new Error(member.error);
      },
      sleep: (ms) => new Promise((r) => setTimeout(r, ms)),
      now: () => Date.now(),
    };
    try {
      const done = await setUpModelAccess(deps, on ? { host: on } : again ? { rented: again } : {}, (s) => {
        if (!alive.current) return;
        if (s.step === "starting") setRented(s.id);
        if (s.step === "configuring") setHostId(s.id);
        setWaiting(s.step === "starting");
        setRows((rs) => apply(rs, s));
      }, () => !alive.current);
      if (!alive.current) return;
      setHostId(done.host.id);
      accessChanged();
      setState("signin");
    } catch (e) {
      if (!alive.current) return;
      setWaiting(false);
      setError(message(e));
      setState("failed");
      accessChanged();
    }
  };

  useEffect(() => {
    alive.current = true;
    if (!started.current) {
      started.current = true;
      void run(picked);
    }
    return () => {
      alive.current = false;
    };
    // Once, as it opens.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const hostName = host?.name ?? "the sandbox";
  // THE NOTICE names the machines that will use it (the one being rented isn't one of them).
  const others = [...data.machines.values()]
    .map((r) => r.value)
    .filter((m) => m.id !== hostId && !(m.sandbox && m.name === "model-access" && !hostId))
    .map((m) => m.name)
    .sort();
  return (
    <Dialog
      open={open}
      onClose={onClose}
      onExited={onExited}
      busy={state === "busy" && !waiting}
      className="sm:w-[min(520px,100%)]"
      title="Set up model access"
      lead={`Your own gateway, on ${picked ? (host?.name ?? "the machine you picked") : "a small sandbox of yours"}: every machine of yours reaches its models through it, and new sandboxes do too.`}
      footer={
        <>
          <span className="ml-auto" />
          {state === "failed" ? (
            <>
              <button type="button" onClick={onClose} className="h-8 rounded-lg px-3 text-[12.5px] text-muted hover:text-fg">
                Close
              </button>
              <button type="button" onClick={() => void run(hostId ?? picked, hostId ? undefined : (rented ?? undefined))} className={primaryBtn}>
                Try again
              </button>
            </>
          ) : (
            <>
              {waiting && (
                <button type="button" onClick={onClose} className="h-8 rounded-lg px-3 text-[12.5px] text-muted hover:text-fg" title="It keeps starting in Sandboxes; set model access up on it from its card">
                  Stop waiting
                </button>
              )}
              <button type="button" disabled={state === "busy"} onClick={onClose} className={primaryBtn}>
                {state === "busy" ? <span className="shimmer">Setting up…</span> : "Done"}
              </button>
            </>
          )}
        </>
      }
    >
      <div className="space-y-3 pt-1">
        <Steps rows={rows} failed={state === "failed" ? error : null} />
        {error && (
          <p role="alert" className="text-[12px] text-danger">
            {error}
          </p>
        )}
        <p data-gateway-notice className="text-[11.5px] leading-snug text-subtle">
          {noticeText(hostName, others.length ? { kind: "machines", names: others } : { kind: "sandboxes" }, false)}
        </p>
        {state === "signin" && host && <GatewaySignIn host={host} lead />}
      </div>
    </Dialog>
  );
}

/**
 * Model access first in a machine's Endpoints: nothing once it uses the gateway (its endpoint,
 * below, says so with the notice), "Use <gateway>" when the owner has one, else "Set up model
 * access" with running it on this machine as the quiet way. The dialog outlives the offer: once
 * the machine joins, the offer goes but the sign-in step stays.
 */
export function MachineModelAccess({ machine, uses }: { machine: Machine; uses: boolean }) {
  const { services, owner, readOnly } = useAgents();
  const g = useGatewayPlan();
  const [setup, setSetup] = useState<{ host?: string } | null>(null);
  const kept = useKept(setup);
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const member = g.plan?.members?.find((m) => m.machine === machine.id);
  const joined = !!member?.client && !member.error;
  const offer = !readOnly && !g.unavailable && g.plan !== undefined && !uses && !joined;
  const join = async () => {
    const api = services?.gateway;
    if (!g.plan || !api) return;
    setBusy(true);
    setProblem(null);
    try {
      const providers = joinProviders(machine, new Set());
      const url = joinUrl(machine, g.plan, g.host, g.info?.settings.port ?? GATEWAY_PORT);
      await api.join(owner, { machine: machine.id, ...(url ? { url } : {}), ...(providers ? { providers } : {}) });
      const error = (await api.get(owner))?.members?.find((x) => x.machine === machine.id)?.error;
      if (error) throw new Error(error);
    } catch (e) {
      setProblem(message(e));
    } finally {
      await g.reload();
      setBusy(false);
    }
  };
  const canHost = !hostProblem(machine);
  return (
    <>
      {offer && (
        <div className="px-3.5 py-3 text-[13px]" role="group" aria-label="Model access">
          <div className="flex flex-wrap items-start gap-3">
            <span className="grid size-6 shrink-0 place-items-center rounded-md border border-line-2 bg-panel-2 text-muted inset-shadow-highlight" aria-hidden>
              <Sparkles className="size-3.5" strokeWidth={1.5} />
            </span>
            <div className="min-w-0 flex-1">
              <h4 className="truncate font-medium tracking-[-0.01em]">{g.plan ? gatewayName(g.host) : "Model access"}</h4>
              <p className="mt-0.5 text-[12px] text-subtle">
                {g.plan
                  ? (reachLine(machine, g.plan, g.host) ?? `Its agents reach their models through your gateway, with a key of ${machine.name}'s own.`)
                  : "Your own gateway: every machine of yours on it, new sandboxes too, signed in to a subscription or an API key once."}
              </p>
            </div>
            {g.plan ? (
              <button type="button" disabled={busy || !reachable(machine)} onClick={() => void join()} className={primaryBtn}>
                {busy ? <span className="shimmer">Joining…</span> : `Use ${g.host?.name ?? "the gateway"}`}
              </button>
            ) : (
              <button type="button" onClick={() => setSetup({})} className={primaryBtn}>
                <Sparkles className="size-3.5" strokeWidth={1.5} /> Set up model access
              </button>
            )}
          </div>
          {g.plan ? (
            <GatewayNotice className="mt-2.5" host={g.host?.name ?? "the gateway's computer"} who={{ kind: "this" }} fallback={!!g.plan.fallback} self={g.plan.host === machine.id} />
          ) : (
            <p className="mt-2 pl-9 text-[11.5px] leading-snug text-subtle">
              {ONE_CLICK_LINE}
              {canHost && (
                <>
                  {" "}
                  <button type="button" onClick={() => setSetup({ host: machine.id })} className="text-muted underline-offset-2 hover:text-fg hover:underline">
                    Run it on {machine.name} instead
                  </button>
                </>
              )}
            </p>
          )}
          {(problem ?? member?.error) && (
            <p role="alert" className="mt-1.5 text-[12px] text-danger">
              {problem ?? member?.error}
            </p>
          )}
        </div>
      )}
      {kept.value && <ModelAccessSetup key={kept.key} open={kept.open} onExited={kept.onExited} host={kept.value.host} onClose={() => (setSetup(null), void g.reload())} />}
    </>
  );
}

const API_KINDS: UpstreamKind[] = ["anthropic", "openai"];

/**
 * Accounts on the gateway: a subscription sign-in for each one its host reports, or, on a host that
 * reports none, an API key (Anthropic or OpenAI) sealed to the host here.
 */
export function GatewaySignIn({ host, lead = false, onAdded }: { host: Machine; lead?: boolean; onAdded?: () => void }) {
  const signins = hostSignins(host);
  const accounts = hostAccounts(host);
  return (
    <section aria-label="Sign in on the gateway" className="space-y-2.5 rounded-xl border border-line-2 bg-panel p-3 inset-shadow-highlight">
      {lead && (
        <p className="text-[13px] font-[590] tracking-[-0.01em]">{signins ? "Sign in to a subscription" : "Add an API key"}</p>
      )}
      {accounts.length > 0 && <Accounts host={host} accounts={accounts} />}
      {signins ? <SubscriptionSignIn host={host} providers={signins} onAdded={onAdded} /> : <ApiKey host={host} onAdded={onAdded} />}
    </section>
  );
}

const ACCOUNT_STATE: Record<GatewayAccount["state"], string> = { ready: "ready", refreshing: "refreshing", cooling: "cooling down", failed: "failed", signed_out: "signed out" };

export function Accounts({ host, accounts }: { host: Machine; accounts: readonly GatewayAccount[] }) {
  const { client } = useAgents();
  const [busy, setBusy] = useState<string | null>(null);
  const [removeError, setRemoveError] = useState<string | null>(null);
  return (
    <>
    <ul className="divide-y divide-line overflow-hidden rounded-lg border border-line-2" aria-label="Accounts">
      {accounts.map((a) => (
        <li key={a.id} className="flex items-center gap-2 px-2.5 py-1.5 text-[12.5px]">
          <span className={cn("size-1.5 shrink-0 rounded-full", a.state === "ready" ? "bg-ok" : a.state === "failed" || a.state === "signed_out" ? "bg-danger" : "bg-subtle")} aria-hidden />
          <span className="min-w-0 flex-1 truncate">
            {signinName(a.provider)} <span className="text-muted">{a.label ?? a.email ?? ""}</span>
          </span>
          <span className={cn("shrink-0 text-[11.5px]", a.state === "failed" ? "text-danger" : "text-subtle")} title={a.error}>
            {ACCOUNT_STATE[a.state]}
          </span>
          <button
            type="button"
            disabled={busy !== null}
            onClick={async () => {
              const name = `${signinName(a.provider)}${a.label ?? a.email ? ` (${a.label ?? a.email})` : ""}`;
              if (!(await confirmAction(`Remove ${name} from the gateway? Machines using it lose its models until another account is added.`, { action: "Remove", danger: true }))) return;
              setBusy(a.id);
              setRemoveError(null);
              gatewaySigninsOn(client, host)
                .removeAccount(a.id)
                .catch((e: unknown) => setRemoveError(`${name} wasn't removed: ${e instanceof Error ? e.message : String(e)}`))
                .finally(() => setBusy(null));
            }}
            className="rounded px-1 text-[11.5px] text-muted hover:text-danger disabled:opacity-40"
            aria-label={`Remove ${signinName(a.provider)} ${a.label ?? ""}`.trim()}
          >
            {busy === a.id ? <span className="shimmer">Removing…</span> : "Remove"}
          </button>
        </li>
      ))}
    </ul>
    {removeError && (
      <p role="alert" className="mt-1.5 text-[12px] text-danger">
        {removeError}
      </p>
    )}
    </>
  );
}

/**
 * A subscription's sign-in on the host: a device flow shows its code and waits; a browser flow
 * takes the address the browser lands on, sealed here to the host.
 */
function SubscriptionSignIn({ host, providers, onAdded }: { host: Machine; providers: SubscriptionProvider[]; onAdded?: () => void }) {
  const { client } = useAgents();
  const s = gatewaySigninsOn(client, host);
  const [started, setStarted] = useState<GatewaySignin | null>(null);
  const [phase, setPhase] = useState<"pick" | "starting" | "open" | "sending" | "waiting" | "done">("pick");
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  const waiting = (phase === "open" && started?.code) || phase === "waiting" ? started?.id : undefined;
  useEffect(() => {
    if (!waiting) return;
    let gone = false;
    const t = window.setInterval(async () => {
      try {
        const st = await s.status(waiting);
        if (gone) return;
        if (st.state === "done") {
          setPhase("done");
          onAdded?.();
        } else if (st.state !== "waiting") {
          setPhase("pick");
          setError(st.error ?? (st.state === "expired" ? "That sign-in expired. Start again." : "The provider didn't accept the sign-in."));
        }
      } catch (e) {
        if (!gone) (setPhase("pick"), setError(message(e)));
      }
    }, 1500);
    return () => {
      gone = true;
      window.clearInterval(t);
    };
    // The host's commands are the same while the sign-in waits.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [waiting]);
  const start = async (provider: SubscriptionProvider) => {
    setPhase("starting");
    setError(null);
    try {
      setStarted(await s.start(provider));
      setPhase("open");
    } catch (e) {
      setPhase("pick");
      setError(message(e));
    }
  };
  const finish = async () => {
    const el = input.current;
    const pasted = el?.value.trim() ?? "";
    if (!started || !pasted) return;
    // Out of the field before it's sealed and sent.
    if (el) el.value = "";
    setPhase("sending");
    setError(null);
    try {
      const st = await s.finish(started.id, pasted);
      if (st.state === "done") {
        setPhase("done");
        onAdded?.();
      } else if (st.state === "waiting") setPhase("waiting");
      else {
        // A browser sign-in that failed can't take another address: a new one starts over.
        setStarted(null);
        setPhase("pick");
        setError(st.error ?? "The provider didn't accept the sign-in: start again.");
      }
    } catch (e) {
      setPhase("open");
      setError(message(e));
    }
  };
  const cancel = () => {
    if (started && phase !== "done") void s.cancel(started.id).catch(() => null);
    setStarted(null);
    setPhase("pick");
  };
  return (
    <div className="space-y-2">
      {phase === "pick" || phase === "starting" ? (
        <div className="flex flex-wrap gap-1.5">
          {providers.map((p) => (
            <button key={p} type="button" disabled={phase === "starting"} onClick={() => void start(p)} className={smallBtn}>
              <LogIn className="size-3.5" /> {signinName(p)}
            </button>
          ))}
        </div>
      ) : phase === "done" ? (
        <div className="flex items-center gap-2 text-[12.5px]">
          <Check className="size-3.5 text-ok" />
          <span className="min-w-0 flex-1">Signed in. Your machines use it from their next session.</span>
          <button type="button" onClick={cancel} className={smallBtn}>
            Add another
          </button>
        </div>
      ) : (
        <div className="space-y-2 text-[12.5px]">
          <div className="flex flex-wrap items-center gap-2">
            <span className="min-w-0 flex-1">Sign in with your own {started ? signinName(started.provider) : ""} account{started?.code ? ", and enter this code there:" : "."}</span>
            <a href={started?.url} target="_blank" rel="noreferrer noopener" className={smallBtn}>
              Open sign-in <ExternalLink className="size-3.5 opacity-60" />
            </a>
            <button type="button" aria-label="Copy the sign-in link" onClick={() => started && void copyPlain(started.url).then(() => (setCopied(true), window.setTimeout(() => setCopied(false), 1500)))} className={smallBtn}>
              {copied ? <Check className="size-3.5" /> : <ClipboardCopy className="size-3.5" />}
            </button>
          </div>
          {started?.code ? (
            <p className="flex items-center gap-2">
              <span className="rounded-md border border-line-2 px-2 py-1 font-mono text-[13px] tracking-[0.12em]">{started.code}</span>
              <span className="shimmer text-subtle">Waiting for the provider…</span>
            </p>
          ) : (
            <form
              className="flex gap-2"
              onSubmit={(e) => {
                e.preventDefault();
                void finish();
              }}
            >
              <input
                ref={input}
                type="password"
                autoComplete="off"
                spellCheck={false}
                aria-label="The address your browser landed on"
                placeholder="http://localhost:…/callback?code=…"
                disabled={phase !== "open"}
                data-1p-ignore
                data-lpignore="true"
                className={cn(field, "min-w-0 flex-1 font-mono text-[12px]")}
              />
              <button type="submit" disabled={phase !== "open"} className={smallBtn}>
                {phase === "sending" ? <span className="shimmer">Sealing…</span> : phase === "waiting" ? <span className="shimmer">Signing in…</span> : "Add it"}
              </button>
            </form>
          )}
          {!started?.code && <p className="text-[11.5px] text-subtle">Your browser ends on a page that doesn&apos;t load: copy its whole address here. It&apos;s sealed so only {host.name} can read it.</p>}
          <button type="button" onClick={cancel} className="text-[11.5px] text-muted hover:text-fg">
            Cancel
          </button>
        </div>
      )}
      {error && (
        <p role="alert" className="text-[12px] text-danger">
          {error}
        </p>
      )}
    </div>
  );
}

/** An API key on the host: an upstream of the kind, its key sealed to the host here. */
function ApiKey({ host, onAdded }: { host: Machine; onAdded?: () => void }) {
  const { client } = useAgents();
  const [kind, setKind] = useState<UpstreamKind>("anthropic");
  const [key, setKey] = useState("");
  const [busy, setBusy] = useState(false);
  const [done, setDone] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);
  const preset = KIND_PRESETS[kind];
  const add = async () => {
    const typed = key.trim();
    if (!typed) return;
    // The key leaves the field (and the page's state) before anything is sent.
    flushSync(() => setKey(""));
    setBusy(true);
    setError(null);
    try {
      const gw = gatewayOn(client, host);
      const now = host.info?.settings?.gateway?.settings ?? { enabled: true, port: GATEWAY_PORT };
      const upstreams = (now.upstreams ?? []).filter((u) => u.id !== kind);
      await gw.configure({ ...now, enabled: true, upstreams: [...upstreams, { id: kind, name: preset.label, kind }] });
      await gw.setKey(kind, typed);
      setDone((d) => [...new Set([...d, preset.label])]);
      onAdded?.();
    } catch (e) {
      setError(message(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <form
      className="space-y-2"
      onSubmit={(e) => {
        e.preventDefault();
        if (!busy) void add();
      }}
    >
      <p className="text-[12px] leading-snug text-muted">{host.name} reports no subscription sign-ins: give it an API key instead.</p>
      <div className="flex flex-wrap gap-1.5" role="radiogroup" aria-label="Provider">
        {API_KINDS.map((k) => (
          <button key={k} type="button" role="radio" aria-checked={kind === k} onClick={() => setKind(k)} className={cn(smallBtn, kind === k && "border-accent/50 text-fg")}>
            {KIND_PRESETS[k].label}
          </button>
        ))}
      </div>
      <div className="flex gap-2">
        <input
          type="password"
          autoComplete="off"
          spellCheck={false}
          aria-label={`${preset.label} API key`}
          value={key}
          onChange={(e) => setKey(e.target.value)}
          placeholder={preset.key.placeholder}
          disabled={busy}
          data-1p-ignore
          data-lpignore="true"
          className={cn(field, "min-w-0 flex-1 font-mono text-[12px]")}
        />
        <button type="submit" disabled={busy || !key.trim()} className={smallBtn}>
          <KeyRound className="size-3.5" /> {busy ? <span className="shimmer">Sealing…</span> : "Add key"}
        </button>
      </div>
      <p className="text-[11.5px] text-subtle">Sealed in your browser to {host.name}: roll only carries it encrypted, and never shows it again.</p>
      {done.length > 0 && (
        <p className="flex items-center gap-1.5 text-[12px]" role="status">
          <Check className="size-3.5 text-ok" /> {done.join(" and ")} {done.length === 1 ? "key is" : "keys are"} on {gatewayName(host)}.
        </p>
      )}
      {error && (
        <p role="alert" className="text-[12px] text-danger">
          {error}
        </p>
      )}
    </form>
  );
}
