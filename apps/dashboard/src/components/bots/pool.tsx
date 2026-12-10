import { ArrowDown, ArrowUp, Check, ClipboardCopy, ExternalLink, GripVertical, LogIn, RotateCw, Server, Trash2 } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState, type KeyboardEvent, type PointerEvent } from "react";
import { useReducedMotion } from "@roll/brand";
import { ProviderLogo } from "@/components/agents/provider-logo";
import { confirmAction } from "@/components/confirm-dialog";
import { Switch } from "@/components/ui";
import { agentsApi } from "@/lib/agents-api";
import { sealTo } from "@/lib/agents-seal";
import { viewerBots, type BotOptions, type Pool, type PoolAccount, type PoolAccountState, type PoolCreate, type PoolPatch, type PoolProvider, type PoolSignin } from "@/lib/bots-api";
import { poolOnNewSandbox, poolSandboxes, smallestSize, type PoolSandbox, type RentStep } from "@/lib/pool-host";
import { formatHourly, sandboxesApi, type NewSandbox, type SandboxOffer } from "@/lib/sandboxes-api";
import { copyPlain } from "@/lib/clipboard";
import { ApiError } from "@/lib/code-call";
import { duration, providerName } from "@/lib/bot-state";
import { ChoiceList, errorText, field, ghost, Section, sheet, solid, Tag } from "./app-ui";
import { useNow } from "./clock";
import { EndpointSelect } from "./credential-picker";

/**
 * An org's pool (docs/code/bots.md §6.3): made by an admin on one of the org's machines (one whose
 * config.toml has `[pool]`: roll never installs the proxy), one of its sandboxes whose image
 * carries the pinned proxy, or a sandbox rented for it (`lib/pool-host.ts`); then its accounts
 * (whose, healthy or limited or signed out, how much of each window is used, the order bots try
 * them in, dragged or moved with the keyboard), how it routes and what happens when every account
 * is limited. A member adds their own account by signing in, pastes back the address their
 * browser lands on (sealed in the browser to the pool, never kept here), sets how much of it bots
 * may use, and can take it out.
 */

/** §6.3's one line, where the pool is made and where an account is added: small and plain. */
export const POOL_TERMS = "Pooled subscription sign-ins are outside the providers' terms (read 2026-12-06), and a provider can limit or close an account in the pool.";

const HEALTH: Record<PoolAccountState, { word: string; tone: string; dot: string }> = {
  ready: { word: "Ready", tone: "text-fg/85", dot: "bg-ok" },
  limited: { word: "Limited", tone: "text-fg/85", dot: "bg-fg/50" },
  capped: { word: "At its cap", tone: "text-muted", dot: "bg-fg/40" },
  signed_out: { word: "Signed out", tone: "text-danger", dot: "bg-danger" },
  off: { word: "Off", tone: "text-subtle", dot: "bg-subtle/60" },
  unknown: { word: "Not checked yet", tone: "text-subtle", dot: "bg-subtle/60" },
};

function HealthWord({ account: a, now }: { account: PoolAccount; now: number }) {
  const state = a.enabled ? a.health.state : "off";
  const h = HEALTH[state];
  const reset = a.health.windows.filter((w) => w.used_percent >= 100 && w.resets_at).sort((x, y) => (x.resets_at ?? 0) - (y.resets_at ?? 0))[0];
  return (
    <span className={`inline-flex items-center gap-1.5 text-[12px] ${h.tone}`}>
      <span aria-hidden className={`size-1.5 rounded-full ${h.dot}`} />
      {h.word}
      {state === "limited" && reset?.resets_at ? <span className="text-subtle">· frees in {duration(Math.max(0, reset.resets_at - now))}</span> : null}
      {state === "capped" ? <span className="text-subtle">· {a.cap_percent}% used</span> : null}
    </span>
  );
}

function Windows({ account: a }: { account: PoolAccount }) {
  if (!a.health.windows.length) return null;
  return (
    <span className="flex items-center gap-3">
      {a.health.windows.map((w) => {
        const capped = w.used_percent >= a.cap_percent;
        return (
          <span key={w.id} className="flex items-center gap-1.5 text-[11.5px] text-subtle" title={`${w.id === "5h" ? "The 5-hour window" : "The week"}: ${w.used_percent}% used`}>
            <span className="font-mono">{w.id}</span>
            <span className="relative h-[3px] w-14 overflow-hidden rounded-full bg-line">
              <span className={`absolute inset-y-0 left-0 rounded-full transition-[width] duration-500 ease-out ${w.used_percent >= 100 ? "bg-fg/70" : capped ? "bg-fg/55" : "bg-fg/35"}`} style={{ width: `${Math.min(100, w.used_percent)}%` }} />
              {a.cap_percent < 100 && <span aria-hidden className="absolute inset-y-0 w-px bg-fg/70" style={{ left: `${a.cap_percent}%` }} />}
            </span>
            <span className="w-8 font-mono tabular-nums">{w.used_percent}%</span>
          </span>
        );
      })}
    </span>
  );
}

/** The provider's logo for a pool account (the agents' logos are keyed by their own ids). */
const poolLogo = (provider: PoolProvider | string) => ({ id: provider === "antigravity" ? "acp:antigravity" : provider, name: providerName(provider) });

/** What a host needs to run the pool, said once where it's made and where it fails. */
function PoolNeeds({ org, sandbox = false }: { org: string; sandbox?: boolean }) {
  if (sandbox)
    return (
      <p className="text-[12.5px] leading-relaxed text-muted">
        A sandbox runs the proxy release its image carries, pinned and checked before every start. roll never downloads or installs it at runtime. Sandboxes share no network yet, so only bots at home on this sandbox reach its pool.
      </p>
    );
  return (
    <p className="text-[12.5px] leading-relaxed text-muted">
      A pool runs on one of {org}&apos;s machines whose <span className="font-mono text-[12px]">config.toml</span> has a <span className="font-mono text-[12px]">[pool]</span> section naming the proxy (<span className="font-mono text-[12px]">proxy = &quot;/path/to/cli-proxy-api&quot;</span>), or on a sandbox, whose image carries a pinned release. roll never downloads or installs it: on a machine, put it there, add the section, and restart <span className="font-mono text-[12px]">roll agent up</span>.
    </p>
  );
}

// ── making one ──

/** The new sandbox's steps, in order, as the person reads them. */
const RENT_STEPS: { step: Exclude<RentStep["step"], "done">; words: string }[] = [
  { step: "renting", words: "Rent a sandbox" },
  { step: "starting", words: "Wait for it to start (about a minute)" },
  { step: "making", words: "Set the pool up on it" },
];

function RentProgress({ at, failed }: { at: RentStep["step"]; failed: boolean }) {
  const reached = at === "done" ? RENT_STEPS.length : RENT_STEPS.findIndex((s) => s.step === at);
  return (
    <ol aria-label="Renting a sandbox for the pool" className="space-y-1.5 pt-1">
      {RENT_STEPS.map((s, i) => {
        const done = i < reached;
        const now = i === reached;
        return (
          <li key={s.step} className={`flex items-center gap-2 text-[12.5px] ${done ? "text-fg/85" : now ? (failed ? "text-danger" : "text-fg") : "text-subtle"}`} aria-current={now ? "step" : undefined}>
            <span aria-hidden className="grid size-3.5 place-items-center">
              {done ? <Check className="size-3.5 text-ok" strokeWidth={1.5} /> : <span className={`size-1.5 rounded-full ${now ? (failed ? "bg-danger" : "bg-accent") : "bg-subtle/60"}`} />}
            </span>
            {now && !failed ? <span className="shimmer">{s.words}…</span> : s.words}
          </li>
        );
      })}
    </ol>
  );
}

const NEW_SANDBOX = "new-sandbox";
const sandboxValue = (machine: string) => `sandbox:${machine}`;

export function CreatePool({ org, options, onMade }: { org: string; options: BotOptions | null; onMade: (p: Pool) => void }) {
  const machines = (options?.homes ?? []).flatMap((h) => (h.home.kind === "machine" ? [{ id: h.home.id, label: h.label, online: h.online }] : []));
  // The org's sandboxes (a sandbox hosts it when its daemon carries the proxy) and whether new
  // ones can be rented, read once; either missing just leaves its choices out.
  const [sandboxes, setSandboxes] = useState<PoolSandbox[]>([]);
  const [offer, setOffer] = useState<SandboxOffer | null>(null);
  useEffect(() => {
    let live = true;
    void agentsApi.machines(org).then((ms) => live && setSandboxes(poolSandboxes(ms)), () => null);
    void sandboxesApi.list(org).then((l) => live && setOffer((l.enabled && smallestSize(l.sizes)) || null), () => null);
    return () => {
      live = false;
    };
  }, [org]);
  const [picked, setPicked] = useState<string | null>(null);
  const capable = sandboxes.find((s) => s.can);
  const host = picked ?? (machines.find((m) => m.online) ?? machines[0])?.id ?? (capable ? sandboxValue(capable.id) : offer ? NEW_SANDBOX : "");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [rent, setRent] = useState<RentStep["step"] | null>(null);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);
  const choices = [
    ...machines.map((m) => ({ value: m.id, label: m.label, means: m.online ? "Online. The pool is offline whenever this machine is." : "Offline now: the pool is set up when it's back." })),
    ...sandboxes.map((s) => ({
      value: sandboxValue(s.id),
      label: s.label,
      means: "A sandbox whose image carries the proxy. It wakes for pool turns; only bots at home on it reach the pool.",
      disabled: !s.can,
      why: s.why ?? undefined,
    })),
    ...(offer
      ? [
          {
            value: NEW_SANDBOX,
            label: "Rent a new sandbox for it",
            means: `The smallest size (${offer.name}${formatHourly(offer.hourly) ? `, ${formatHourly(offer.hourly)}` : ""}), paid by ${org}, with nothing else on it. It sleeps when no pool turn runs. Sandboxes share no network yet, so bots on other machines wait for the pool, saying why.`,
          },
        ]
      : []),
  ];
  const make = async () => {
    setBusy(true);
    setError(null);
    setRent(host === NEW_SANDBOX ? "renting" : null);
    try {
      if (host === NEW_SANDBOX) {
        const deps = {
          list: () => sandboxesApi.list(org),
          create: (req: NewSandbox) => sandboxesApi.create(org, req),
          machines: () => agentsApi.machines(org),
          createPool: (body: PoolCreate) => viewerBots.createPool(org, body),
          sleep: (ms: number) => new Promise<void>((r) => setTimeout(r, ms)),
          now: () => Date.now(),
        };
        const pool = await poolOnNewSandbox(deps, (s) => alive.current && setRent(s.step), () => !alive.current);
        if (alive.current) onMade(pool);
        return;
      }
      const sandbox = sandboxes.find((s) => sandboxValue(s.id) === host);
      const body: PoolCreate = sandbox ? { host: { kind: "sandbox", id: sandbox.id } } : { host: { kind: "machine", id: host } };
      onMade(await viewerBots.createPool(org, body));
    } catch (e) {
      if (!alive.current) return;
      setError(errorText(e));
      setBusy(false);
      // A sandbox rented before the failure is listed (and picked once it's up).
      void agentsApi.machines(org).then((ms) => alive.current && setSandboxes(poolSandboxes(ms)), () => null);
    }
  };
  return (
    <div className={`${sheet} overflow-hidden`}>
      <div className="border-b border-line px-5 py-4">
        <p className="text-[14px] font-semibold tracking-[-0.02em]">Make a pool</p>
        <p className="mt-1 max-w-[62ch] text-[12.5px] leading-relaxed text-muted">
          A pool is a proxy on one of {org}&apos;s machines or sandboxes: members sign their own Claude or ChatGPT accounts in to it, and bots set to the pool run on them, one after another as each fills up. The sign-ins stay on that host; roll never sees them.
        </p>
      </div>
      <ol className="divide-y divide-line">
        <li className="space-y-2.5 px-5 py-4">
          <p className="text-[12.5px] font-medium">
            <span className="mr-2 font-mono text-subtle">1</span>Where it runs
          </p>
          <PoolNeeds org={org} />
          {choices.length ? (
            <ChoiceList name="pool-host" label="Where the pool runs" value={host} onChange={(v) => !busy && setPicked(v)} options={choices} />
          ) : (
            <p className="rounded-lg border border-dashed border-line-2 px-3.5 py-3 text-[12.5px] leading-relaxed text-muted">
              {org} has no machines yet. Run <span className="font-mono text-[12px]">roll agent up</span> on the computer that will host the pool, signed in to {org}, and it shows here.
            </p>
          )}
          {rent && <RentProgress at={rent} failed={!!error} />}
        </li>
        <li className="px-5 py-4">
          <p className="mb-1 text-[12.5px] font-medium">
            <span className="mr-2 font-mono text-subtle">2</span>Members add their accounts
          </p>
          <p className="text-[12.5px] leading-relaxed text-muted">Each member adds their own from Settings → Bots → Pool, and decides how much of it bots may use. You set the order bots try them in.</p>
        </li>
      </ol>
      <div className="flex flex-wrap items-center justify-between gap-3 border-t border-line px-5 py-3">
        <p className="max-w-[60ch] text-[12px] leading-snug text-subtle">{POOL_TERMS}</p>
        <span className="flex items-center gap-3">
          {error && <span className="text-[12px] text-danger">{error}</span>}
          <button type="button" disabled={busy || !host} onClick={() => void make()} className={solid}>
            {busy ? <span className="shimmer">{rent ? "Renting…" : "Making…"}</span> : host === NEW_SANDBOX ? "Rent and make the pool" : "Make the pool"}
          </button>
        </span>
      </div>
    </div>
  );
}

// ── the pool ──

export function PoolView({ org, label = org, pool: initial, admin, viewer, options, onGone }: { org: string; label?: string; pool: Pool; admin: boolean; viewer: string | null; options: BotOptions | null; onGone: () => void }) {
  const [pool, setPool] = useState(initial);
  useEffect(() => setPool(initial), [initial]);
  const now = useNow(true, Math.floor(Date.now() / 1000));
  // A pool being made, or a sign-in about to land: read it again shortly.
  useEffect(() => {
    if (pool.state !== "creating" && pool.state !== "removing") return;
    const t = window.setInterval(() => void viewerBots.pool(org).then((p) => p && setPool(p)), 1500);
    return () => window.clearInterval(t);
  }, [pool.state, org]);
  const [checking, setChecking] = useState(false);
  const [removeError, setRemoveError] = useState<string | null>(null);
  const reload = () => void viewerBots.pool(org).then((p) => (p ? setPool(p) : onGone()));
  // Reading the pool sets it up again on its machine when it isn't ready.
  const checkAgain = () => {
    setChecking(true);
    void viewerBots
      .pool(org)
      .then((p) => (p ? setPool(p) : onGone()), () => null)
      .finally(() => setChecking(false));
  };
  const mine = pool.accounts.filter((a) => a.member === viewer);
  const healthy = pool.accounts.filter((a) => a.enabled && a.health.state === "ready").length;
  return (
    <div className="space-y-10">
      <div className={`${sheet} flex flex-wrap items-center gap-x-6 gap-y-3 px-5 py-4`}>
        <span className="flex items-center gap-2.5">
          <span className="grid size-8 place-items-center rounded-lg border border-line-2 text-muted">
            <Server className="size-4" />
          </span>
          <span>
            <span className="block text-[13.5px] font-medium">{pool.state === "creating" ? <span className="shimmer">Setting the pool up…</span> : pool.state === "unreachable" ? "The pool isn't running" : pool.state === "removing" ? "Removing the pool…" : `${label}'s pool`}</span>
            <span className="block text-[12px] text-muted">
              On {pool.host.label}
              {pool.proxy_version ? ` · ${pool.proxy_version}` : ""}
            </span>
          </span>
        </span>
        <Stat label="Accounts" value={admin ? `${healthy} of ${pool.accounts.length} ready` : `${mine.length} yours`} />
        <Stat label="Running now" value={`${pool.live} of ${pool.live_limit}`} />
        <Stat label="Order" value={pool.strategy === "fill_first" ? "Fill one, then the next" : pool.strategy === "round_robin" ? "Take turns" : "By weight"} />
        {pool.error && (
          <div role="alert" className="basis-full space-y-2 border-t border-line pt-3">
            <p className="text-[12.5px] leading-relaxed text-danger">{pool.error.charAt(0).toUpperCase() + pool.error.slice(1)}{/[.!?]$/.test(pool.error) ? "" : "."}</p>
            {admin && <PoolNeeds org={label} sandbox={pool.host.kind === "sandbox"} />}
            <button type="button" onClick={checkAgain} disabled={checking} className={ghost}>
              <RotateCw className={`size-3.5 ${checking ? "animate-spin motion-reduce:animate-none" : ""}`} />
              {checking ? "Checking…" : "Try again"}
            </button>
          </div>
        )}
      </div>

      {admin ? (
        <Section title="Accounts" lead="Bots try them from the top. Drag a row by its grip, or focus it and press Alt with an arrow, to change the order.">
          <AccountOrder org={org} pool={pool} now={now} viewer={viewer} onChanged={setPool} onReload={reload} />
        </Section>
      ) : (
        <Section title="Your accounts in the pool" lead="Only you and the org's admins see them. Bots use them up to the cap you set.">
          {mine.length ? (
            <ul className={`${sheet} divide-y divide-line overflow-hidden`}>
              {mine.map((a) => (
                <MyAccount key={a.id} org={org} account={a} now={now} onChanged={reload} />
              ))}
            </ul>
          ) : (
            <p className="text-[13px] text-muted">None yet.</p>
          )}
        </Section>
      )}

      {admin && mine.length > 0 && (
        <Section title="Your own" lead="How much of your own accounts bots may use.">
          <ul className={`${sheet} divide-y divide-line overflow-hidden`}>
            {mine.map((a) => (
              <MyAccount key={a.id} org={org} account={a} now={now} onChanged={reload} />
            ))}
          </ul>
        </Section>
      )}

      {(pool.join_policy === "own_choice" || admin) && (
        <Section title="Add your account" lead={pool.join_policy === "org_accounts" ? "This pool takes the org's own accounts; admins add them." : "Sign in with your own Claude or ChatGPT account. It stays yours: you can cap it or take it out at any time."}>
          <AddAccount org={org} pool={pool} onAdded={reload} />
        </Section>
      )}

      {admin && (
        <Section title="How it routes" lead="What bots set to the pool do when an account fills up, and when every account has.">
          <PoolSettings org={org} pool={pool} options={options} onSaved={setPool} />
        </Section>
      )}

      {admin && (
        <Section title="Remove the pool" lead="Its machine stops the proxy and deletes every sign-in in it. Bots set to the pool wait until you choose something else for them. Each member whose account was in it is told.">
          <button
            type="button"
            onClick={async () => {
              if (!(await confirmAction(`Remove ${label}'s pool? Every sign-in in it is deleted, and members aren't told.`, { action: "Remove", danger: true }))) return;
              await viewerBots.removePool(org).then(onGone, (e) => setRemoveError(errorText(e)));
            }}
            className="inline-flex h-7 items-center rounded-lg border border-danger/40 px-2.5 text-[12.5px] text-danger transition-colors duration-150 hover:bg-danger/[0.08]"
          >
            Remove the pool
          </button>
          {removeError && <p className="mt-2 text-[12px] text-danger">{removeError}</p>}
        </Section>
      )}
    </div>
  );
}

function Stat({ label, value }: { label: string; value: string }) {
  return (
    <span className="min-w-0">
      <span className="block text-[11.5px] text-subtle">{label}</span>
      <span className="block text-[13px]">{value}</span>
    </span>
  );
}

/** How far a row's slide (see `AccountOrder`) has it from where it sits, in px. */
const slid = (el: HTMLElement) => {
  const t = getComputedStyle(el).transform;
  return t === "none" ? 0 : new DOMMatrixReadOnly(t).m42;
};

/**
 * The accounts in the order bots try them: drag a row by its grip (pointer events, so a finger works
 * too; Escape puts it back), or Alt+↑/↓ on a focused row, or its arrow buttons.
 */
function AccountOrder({ org, pool, now, viewer, onChanged, onReload }: { org: string; pool: Pool; now: number; viewer: string | null; onChanged: (p: Pool) => void; onReload: () => void }) {
  const [order, setOrder] = useState(pool.accounts);
  const [drag, setDrag] = useState<{ id: string; from: number; before: PoolAccount[] } | null>(null);
  const [said, setSaid] = useState("");
  const [error, setError] = useState<string | null>(null);
  const rows = useRef(new Map<string, HTMLLIElement>());
  const reduced = useReducedMotion();
  // Rows slide to their new place when the order changes (a drag, the arrows, a poll), from where
  // they're seen now, so a row that's still sliding carries on from there instead of jumping.
  const tops = useRef(new Map<string, number>());
  useLayoutEffect(() => {
    const was = tops.current;
    tops.current = new Map();
    for (const [id, el] of rows.current) {
      if (!el.isConnected) {
        rows.current.delete(id);
        continue;
      }
      const sliding = slid(el);
      for (const a of el.getAnimations?.() ?? []) if (a.id === "slide") a.cancel();
      tops.current.set(id, el.offsetTop);
      const from = (was.get(id) ?? el.offsetTop) + sliding - el.offsetTop;
      if (from && !reduced) el.animate?.([{ transform: `translateY(${from}px)` }, { transform: "none" }], { id: "slide", duration: 180, easing: "cubic-bezier(0.23, 1, 0.32, 1)" });
    }
  }, [order]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => {
    if (!drag) setOrder(pool.accounts);
    // A poll that lands mid-drag waits for the drop.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [pool.accounts]);
  // Bots try the highest priority first: the top row gets the most, each one under it one less,
  // and only the rows whose number changes are sent.
  const save = async (id: string, next: PoolAccount[], before: PoolAccount[]) => {
    const to = next.findIndex((a) => a.id === id);
    setOrder(next);
    setSaid(`${next[to].label} moved to ${to + 1} of ${next.length}.`);
    setError(null);
    const ranked = next.map((x, i) => ({ ...x, priority: next.length - i }));
    try {
      for (const a of ranked) if (a.priority !== next.find((x) => x.id === a.id)?.priority) await viewerBots.patchAccount(org, a.id, { priority: a.priority });
      onChanged({ ...pool, accounts: ranked });
    } catch (e) {
      setOrder(before);
      setError(errorText(e));
      onReload();
    }
  };
  const move = (id: string, to: number, focus = false) => {
    const from = order.findIndex((a) => a.id === id);
    if (from < 0 || to < 0 || to >= order.length || from === to) return;
    const next = [...order];
    next.splice(to, 0, ...next.splice(from, 1));
    if (focus) requestAnimationFrame(() => rows.current.get(id)?.focus());
    void save(id, next, order);
  };
  // A drag lives on the window: moving a row in the list drops its focus and its pointer capture.
  const live = useRef(order);
  live.current = order;
  useEffect(() => {
    if (!drag) return;
    const at = (list: PoolAccount[]) => list.findIndex((a) => a.id === drag.id);
    const end = (keep: boolean) => {
      setDrag(null);
      requestAnimationFrame(() => rows.current.get(drag.id)?.focus({ preventScroll: true }));
      if (!keep) return setOrder(drag.before);
      if (at(live.current) !== drag.from) void save(drag.id, live.current, drag.before);
    };
    // The row goes where the pointer is: past the middle of the rows it's passed.
    const follow = (e: globalThis.PointerEvent) => {
      const others = live.current.filter((a) => a.id !== drag.id);
      const to = others.filter((a) => {
        const el = rows.current.get(a.id);
        if (!el) return false;
        const r = el.getBoundingClientRect();
        // Where the row sits, not where its slide shows it, or a row would swap back and forth.
        return e.clientY > r.top - slid(el) + r.height / 2;
      }).length;
      if (to === at(live.current)) return;
      live.current = [...others.slice(0, to), live.current[at(live.current)], ...others.slice(to)];
      setOrder(live.current);
    };
    const drop = () => end(true);
    const cancel = () => end(false);
    const key = (e: globalThis.KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      e.stopPropagation();
      end(false);
    };
    window.addEventListener("pointermove", follow);
    window.addEventListener("pointerup", drop);
    window.addEventListener("pointercancel", cancel);
    window.addEventListener("keydown", key, true);
    return () => {
      window.removeEventListener("pointermove", follow);
      window.removeEventListener("pointerup", drop);
      window.removeEventListener("pointercancel", cancel);
      window.removeEventListener("keydown", key, true);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [drag]);
  const onKey = (e: KeyboardEvent<HTMLLIElement>, id: string, i: number) => {
    if (!e.altKey || (e.key !== "ArrowUp" && e.key !== "ArrowDown")) return;
    e.preventDefault();
    move(id, e.key === "ArrowUp" ? i - 1 : i + 1, true);
  };
  const grab = (e: PointerEvent<HTMLSpanElement>, id: string, i: number) => {
    if (e.button !== 0 || drag) return;
    e.preventDefault();
    rows.current.get(id)?.focus({ preventScroll: true });
    setError(null);
    setDrag({ id, from: i, before: order });
  };
  if (!order.length) return <p className="text-[13px] text-muted">No accounts yet. Members add their own below.</p>;
  return (
    <div className="space-y-2">
      <ol className={`${sheet} divide-y divide-line overflow-hidden`} aria-label="Accounts, in the order bots try them">
        {order.map((a, i) => (
          <li
            key={a.id}
            ref={(el) => {
              if (el) rows.current.set(a.id, el);
            }}
            tabIndex={0}
            onKeyDown={(e) => onKey(e, a.id, i)}
            aria-label={`${i + 1}. ${a.label}`}
            className={`group relative flex flex-wrap items-center gap-x-3 gap-y-1.5 px-3 py-3 outline-none transition-[background-color,opacity] duration-150 focus-visible:bg-fg/[0.04] focus-visible:ring-2 focus-visible:ring-accent/60 focus-visible:ring-inset sm:flex-nowrap ${drag?.id === a.id ? "z-10 bg-fg/[0.06]" : ""}`}
          >
            <span
              aria-hidden
              onPointerDown={(e) => grab(e, a.id, i)}
              className={`-my-2 -ml-1 grid h-9 w-6 shrink-0 touch-none place-items-center rounded-md select-none ${drag?.id === a.id ? "cursor-grabbing text-fg" : "cursor-grab text-subtle/70 group-hover:text-subtle"}`}
            >
              <GripVertical className="size-4" />
            </span>
            <span className="w-4 shrink-0 font-mono text-[12px] text-subtle tabular-nums">{i + 1}</span>
            <ProviderLogo provider={poolLogo(a.provider)} className="size-4 shrink-0" />
            <span className="min-w-0 flex-1">
              <span className="flex items-center gap-2">
                <span className="truncate text-[13px] font-medium">{a.label}</span>
                {a.member === viewer && <Tag>Yours</Tag>}
                {!a.member && <Tag>The org&apos;s</Tag>}
              </span>
              <span className="mt-0.5 flex flex-wrap items-center gap-x-3 gap-y-1">
                <HealthWord account={a} now={now} />
                <span className="text-[11.5px] text-subtle">{a.member ? `@${a.member}` : `added by @${a.added_by}`}{a.cap_percent < 100 ? ` · capped at ${a.cap_percent}%` : ""}</span>
              </span>
            </span>
            <span className="order-last w-full pl-[52px] sm:order-none sm:w-auto sm:pl-0">
              <Windows account={a} />
            </span>
            <span className="flex shrink-0 items-center gap-1">
              <button type="button" aria-label={`Move ${a.label} up`} disabled={i === 0} onClick={() => move(a.id, i - 1, true)} className="grid size-9 place-items-center rounded-md text-subtle transition-colors duration-150 outline-none hover:bg-fg/[0.06] hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/60 disabled:opacity-25 sm:size-7">
                <ArrowUp className="size-3.5" />
              </button>
              <button type="button" aria-label={`Move ${a.label} down`} disabled={i === order.length - 1} onClick={() => move(a.id, i + 1, true)} className="grid size-9 place-items-center rounded-md text-subtle transition-colors duration-150 outline-none hover:bg-fg/[0.06] hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/60 disabled:opacity-25 sm:size-7">
                <ArrowDown className="size-3.5" />
              </button>
              <Switch
                checked={a.enabled}
                aria-label={`Bots use ${a.label}`}
                onChange={(v) => {
                  setOrder((o) => o.map((x) => (x.id === a.id ? { ...x, enabled: v } : x)));
                  void viewerBots.patchAccount(org, a.id, { enabled: v }).catch((e) => setError(errorText(e)));
                }}
              />
            </span>
          </li>
        ))}
      </ol>
      <p className="sr-only" aria-live="polite">
        {said}
      </p>
      {error && <p className="text-[12px] text-danger">{error}</p>}
      {order.some((a) => a.health.state === "signed_out") && (
        <p className="text-[12.5px] text-muted">
          A signed-out account is skipped until its member signs it in again.{" "}
          <button type="button" onClick={onReload} className="text-fg/80 underline decoration-line-3 underline-offset-2 hover:decoration-fg/60">
            Check again
          </button>
        </p>
      )}
    </div>
  );
}

/** One of the member's own accounts: its cap, on and off, and taking it out. */
function MyAccount({ org, account: a, now, onChanged }: { org: string; account: PoolAccount; now: number; onChanged: () => void }) {
  const [cap, setCap] = useState(a.cap_percent);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => setCap(a.cap_percent), [a.cap_percent]);
  const saveCap = (v: number) => void viewerBots.patchAccount(org, a.id, { cap_percent: v }).then(onChanged, (e) => setError(errorText(e)));
  return (
    <li className="space-y-3 px-4 py-3.5">
      <div className="flex flex-wrap items-center gap-3">
        <ProviderLogo provider={poolLogo(a.provider)} className="size-4 shrink-0" />
        <span className="min-w-0 flex-1">
          <span className="block truncate text-[13px] font-medium">{a.label}</span>
          <HealthWord account={a} now={now} />
        </span>
        <Windows account={a} />
        <Switch checked={a.enabled} aria-label={`Bots use ${a.label}`} onChange={(v) => void viewerBots.patchAccount(org, a.id, { enabled: v }).then(onChanged, (e) => setError(errorText(e)))} />
      </div>
      <div className="flex flex-wrap items-center gap-3 pl-7">
        <label htmlFor={`cap-${a.id}`} className="text-[12.5px] text-muted">
          Bots may use
        </label>
        <input
          id={`cap-${a.id}`}
          type="range"
          min={10}
          max={100}
          step={10}
          value={cap}
          onChange={(e) => setCap(Number(e.target.value))}
          onPointerUp={() => cap !== a.cap_percent && saveCap(cap)}
          onKeyUp={() => cap !== a.cap_percent && saveCap(cap)}
          className="w-40 accent-[var(--fg)]"
        />
        <span className="text-[12.5px]">
          <span className="inline-block w-10 font-mono tabular-nums">{cap}%</span>
          <span className="text-subtle">of each window. The rest stays yours.</span>
        </span>
        <button
          type="button"
          onClick={async () => {
            if (!(await confirmAction(`Take ${a.label} out of the pool? Its sign-in is deleted from the pool.`, { action: "Take it out", danger: true }))) return;
            await viewerBots.removeAccount(org, a.id).then(onChanged, (e) => setError(errorText(e)));
          }}
          className="ml-auto inline-flex h-7 items-center gap-1.5 rounded-lg px-2 text-[12.5px] text-muted transition-colors hover:bg-fg/[0.05] hover:text-danger"
        >
          <Trash2 className="size-3.5" />
          Take it out
        </button>
      </div>
      {error && <p className="pl-7 text-[12px] text-danger">{error}</p>}
    </li>
  );
}

/**
 * Adding one's own account: pick the provider, open its sign-in page, then paste back the address
 * the browser lands on (an error page, by design: the proxy's callback isn't reachable from the
 * browser). The address holds a one-time code, so it's sealed here to the pool's own key before it
 * goes anywhere, and the field is cleared the moment it's sent.
 */
export function AddAccount({ org, pool, onAdded }: { org: string; pool: Pick<Pool, "seal_key" | "state">; onAdded: () => void }) {
  const [signin, setSignin] = useState<PoolSignin | null>(null);
  const [phase, setPhase] = useState<"pick" | "starting" | "open" | "sending" | "waiting" | "done" | "failed">("pick");
  const [error, setError] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const field_ = useRef<HTMLInputElement>(null);
  const openLink = useRef<HTMLAnchorElement>(null);
  const another = useRef<HTMLButtonElement>(null);
  // Focus follows the steps: the sign-in link once it's made, "Add another" once it's in.
  useEffect(() => {
    if (phase === "open" && !field_.current?.value) openLink.current?.focus();
    if (phase === "done") another.current?.focus();
  }, [phase]);
  // Waiting for the pool to finish the sign-in. Keyed on the sign-in alone: the parent re-renders
  // every second (its clock), and a new `onAdded` each time would restart the wait before it asks.
  const added = useRef(onAdded);
  added.current = onAdded;
  const waitingFor = phase === "waiting" ? signin?.id : undefined;
  useEffect(() => {
    if (!waitingFor) return;
    let gone = false;
    const t = window.setInterval(async () => {
      try {
        const s = await viewerBots.signin(org, waitingFor);
        if (gone) return;
        setSignin(s);
        if (s.state === "ok") {
          setPhase("done");
          added.current();
        } else if (s.state === "error") {
          setPhase("failed");
          setError(s.error ?? "The provider didn't accept the sign-in.");
        }
      } catch (e) {
        if (gone) return;
        setPhase("failed");
        setError(errorText(e));
      }
    }, 1000);
    return () => {
      gone = true;
      window.clearInterval(t);
    };
  }, [waitingFor, org]);
  const start = async (provider: string) => {
    setPhase("starting");
    setError(null);
    try {
      setSignin(await viewerBots.startSignin(org, provider));
      setPhase("open");
    } catch (e) {
      setPhase("pick");
      setError(errorText(e));
    }
  };
  const finish = async () => {
    const el = field_.current;
    const pasted = el?.value.trim() ?? "";
    if (!signin || !pasted) return;
    setPhase("sending");
    setError(null);
    try {
      // Sealed here: the plain address never leaves this function, and the field is emptied now.
      const sealed = await sealTo(pool.seal_key, `roll-pool-signin:${signin.id}`, pasted);
      if (el) el.value = "";
      setSignin(await viewerBots.finishSignin(org, signin.id, { sealed }));
      setPhase("waiting");
    } catch (e) {
      if (el) el.value = "";
      setPhase("open");
      const said = errorText(e);
      setError(e instanceof ApiError && e.status === 410 ? "That sign-in expired (they last five minutes). Start again." : e instanceof ApiError && e.status === 400 ? "The pool couldn't use that address. Copy the whole address from the page the sign-in ended on, and paste it again." : said);
    }
  };
  const cancel = () => {
    if (signin && phase !== "done") void viewerBots.cancelSignin(org, signin.id).catch(() => null);
    setSignin(null);
    setPhase("pick");
    setError(null);
  };
  return (
    <div className={`${sheet} overflow-hidden`}>
      {(phase === "pick" || phase === "starting" || phase === "failed") && (pool.state !== "ready" || !pool.seal_key) ? (
        <p className="px-4 py-4 text-[13px] text-muted">Accounts can be added once the pool is running on its machine.</p>
      ) : phase === "pick" || phase === "starting" || phase === "failed" ? (
        <div className="flex flex-wrap gap-2 px-4 py-4">
          {(
            [
              { id: "claude", name: "Claude" },
              { id: "codex", name: "ChatGPT" },
              { id: "antigravity", name: "Antigravity" },
            ] as const
          ).map((p) => (
            <button key={p.id} type="button" disabled={phase === "starting"} onClick={() => void start(p.id)} className={`${ghost} h-9 px-3`}>
              <ProviderLogo provider={poolLogo(p.id)} className="size-4" />
              Sign in with {p.name}
            </button>
          ))}
        </div>
      ) : phase === "done" ? (
        <div className="bot-arrive flex items-center gap-3 px-4 py-4">
          <span className="grid size-7 place-items-center rounded-full border border-line-2 text-ok">
            <Check className="size-3.5" />
          </span>
          <span className="min-w-0 flex-1 text-[13px]">
            <span className="font-medium">{signin?.account?.label ?? "Your account"} is in the pool.</span> <span className="text-muted">Bots may use up to {signin?.account?.cap_percent ?? 50}% of it; change that above.</span>
          </span>
          <button ref={another} type="button" onClick={cancel} className={ghost}>
            Add another
          </button>
        </div>
      ) : (
        <ol className="divide-y divide-line">
          <li className="flex flex-wrap items-center gap-3 px-4 py-3.5">
            <span className="font-mono text-[12px] text-subtle">1</span>
            <span className="min-w-0 flex-1 text-[13px]">Open the sign-in page and sign in with your own {providerName(signin?.provider ?? "claude")} account.</span>
            <a ref={openLink} href={signin?.url} target="_blank" rel="noreferrer noopener" className={solid}>
              <LogIn className="size-3.5" />
              Open sign-in
              <ExternalLink className="size-3.5 opacity-60" />
            </a>
            <button
              type="button"
              onClick={() => {
                if (signin) void copyPlain(signin.url).then(() => (setCopied(true), window.setTimeout(() => setCopied(false), 1500)));
              }}
              className={ghost}
              aria-label="Copy the sign-in link"
            >
              {copied ? <Check className="size-3.5" /> : <ClipboardCopy className="size-3.5" />}
            </button>
          </li>
          <li className="space-y-2 px-4 py-3.5">
            <p className="flex gap-3 text-[13px]">
              <span className="font-mono text-[12px] text-subtle">2</span>
              <span>Your browser will show an error page. Copy its whole address and paste it here.</span>
            </p>
            <form
              className="flex gap-2 pl-6"
              onSubmit={(e) => {
                e.preventDefault();
                void finish();
              }}
            >
              <input
                ref={field_}
                type="password"
                autoComplete="off"
                spellCheck={false}
                aria-label="The address your browser landed on"
                placeholder="http://localhost:54545/callback?code=…"
                disabled={phase !== "open"}
                className={`${field} min-w-0 flex-1 font-mono text-[12px]`}
              />
              <button type="submit" disabled={phase !== "open"} className={solid}>
                {phase === "sending" ? <span className="shimmer">Sealing…</span> : phase === "waiting" ? <span className="shimmer">Signing in…</span> : "Add it"}
              </button>
            </form>
            <p className="pl-6 text-[12px] text-subtle">Paste the address your browser landed on. roll seals it so only the pool can read it.</p>
          </li>
        </ol>
      )}
      <div className="flex flex-wrap items-center justify-between gap-3 border-t border-line px-4 py-2.5">
        <p className="max-w-[62ch] text-[12px] leading-snug text-subtle">{POOL_TERMS}</p>
        {phase !== "pick" && phase !== "done" && phase !== "failed" && (
          <button type="button" onClick={cancel} className="text-[12px] text-muted hover:text-fg">
            Cancel
          </button>
        )}
      </div>
      {error && <p className="border-t border-line px-4 py-2.5 text-[12px] text-danger">{error}</p>}
    </div>
  );
}

function PoolSettings({ org, pool, options, onSaved }: { org: string; pool: Pool; options: BotOptions | null; onSaved: (p: Pool) => void }) {
  const keys = ["strategy", "when_limited", "fallback_endpoint", "join_policy", "max_live", "monthly_usd"] as const;
  const [v, setV] = useState<PoolPatch>(() => Object.fromEntries(keys.map((k) => [k, pool[k]])));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const dirty = keys.some((k) => v[k] !== pool[k]);
  return (
    <form
      className="space-y-6"
      onSubmit={async (e) => {
        e.preventDefault();
        setBusy(true);
        setError(null);
        try {
          onSaved(await viewerBots.patchPool(org, v));
        } catch (err) {
          setError(errorText(err));
        } finally {
          setBusy(false);
        }
      }}
    >
      <div>
        <p className="mb-2 text-[12.5px] font-medium">Which account a turn uses</p>
        <ChoiceList
          name="strategy"
          label="Which account a turn uses"
          value={v.strategy!}
          onChange={(strategy) => setV({ ...v, strategy })}
          options={[
            { value: "fill_first", label: "Fill one, then the next", means: "Bots use the first account until it reaches its cap, then the second. Fewest accounts touched." },
            { value: "round_robin", label: "Take turns", means: "Each turn goes to the next account in order. Use spreads evenly." },
            { value: "weighted", label: "By weight", means: "Accounts with a higher weight take more of the turns." },
          ]}
        />
      </div>
      <div>
        <p className="mb-2 text-[12.5px] font-medium">When every account is limited</p>
        <ChoiceList
          name="when-limited"
          label="When every account is limited"
          value={v.when_limited!}
          onChange={(when_limited) => setV({ ...v, when_limited, fallback_endpoint: v.fallback_endpoint ?? options?.endpoints[0]?.id ?? null })}
          options={[
            { value: "hold", label: "Wait", means: "Turns wait and start when the first account frees up. Nothing costs money." },
            { value: "fallback", label: "Use the org's key", means: "Turns run on a key until an account frees up. Keys cost money per turn.", more: <EndpointSelect value={v.fallback_endpoint ?? null} onChange={(id) => setV({ ...v, fallback_endpoint: id })} options={options} /> },
          ]}
        />
      </div>
      <div>
        <p className="mb-2 text-[12.5px] font-medium">Whose accounts</p>
        <ChoiceList
          name="join"
          label="Whose accounts"
          value={v.join_policy!}
          onChange={(join_policy) => setV({ ...v, join_policy })}
          options={[
            { value: "own_choice", label: "Members choose to add their own", means: "Each member decides whether to add theirs, and how much of it bots may use." },
            { value: "org_accounts", label: "Only the org's own accounts", means: "Admins add accounts the org pays for. Members add none." },
          ]}
        />
      </div>
      <div className="space-y-3">
      <p className="text-[12.5px] font-medium">Limits</p>
      <label className="flex flex-wrap items-center gap-3 text-[12.5px]">
        <span>At most</span>
        <input inputMode="numeric" value={v.max_live ?? ""} onChange={(e) => setV({ ...v, max_live: e.target.value ? Math.max(1, Number(e.target.value.replace(/\D/g, ""))) : null })} placeholder="no limit" className={`${field} !w-20 font-mono`} />
        <span className="text-muted">turns on the pool at once. More wait their turn. Empty: two for each ready account.</span>
      </label>
      <label className="flex flex-wrap items-center gap-3 text-[12.5px]">
        <span>Stop spending at</span>
        <span className="relative">
          <span className="pointer-events-none absolute top-1/2 left-2.5 -translate-y-1/2 font-mono text-subtle">$</span>
          <input inputMode="decimal" value={v.monthly_usd ?? ""} onChange={(e) => setV({ ...v, monthly_usd: e.target.value ? Math.max(0, Number(e.target.value.replace(/[^\d.]/g, "")) || 0) : null })} placeholder="no cap" className={`${field} !w-24 pl-5 font-mono`} />
        </span>
        <span className="text-muted">a month on the fallback key. Subscriptions cost nothing per turn.</span>
      </label>
      </div>
      <div className="flex items-center justify-end gap-3">
        {error && <span className="mr-auto text-[12px] text-danger">{error}</span>}
        <button type="submit" disabled={!dirty || busy} className={solid}>
          {busy ? <span className="shimmer">Saving…</span> : "Save"}
        </button>
      </div>
    </form>
  );
}
