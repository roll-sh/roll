import { ArrowRight, Bug, Eye, Package, Plus, Settings2 } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { AppShell } from "@/components/app-shell";
import { Link } from "@/components/link";
import { Switch } from "@/components/ui";
import { viewerBots, type BotRow } from "@/lib/bots-api";
import { useInbox } from "@/lib/bots-inbox";
import { newer, usePollWhenDown, useBotStream } from "@/lib/bots-live";
import { TEMPLATES } from "@/lib/bot-templates";
import { useOrgs } from "@/lib/org-scope";
import { ago } from "@/lib/time";
import { againLine, budgetHref, budgetOf, heldWhy, modelName } from "@/lib/bot-state";
import { useWho, errorText, Failed, ghost, H1, LEAD, NoBotsHere, Rows, sheet, solid, Tag, usd } from "./app-ui";
import { BotAvatar } from "./bot-avatar";
import { useNow } from "./clock";
import { predict, useOwnerContext } from "./owner-context";
import { decisionLine } from "@/lib/bot-credential";
import { RunsOn } from "./runs-on";
import { StateGlyph } from "./state-glyph";

const TEMPLATE_ICON = { reviewer: Eye, fixer: Bug, deps: Package } as const;

export const botAppHref = (owner: string, handle: string, tab?: string) => `/app/bots/${encodeURIComponent(owner)}/${encodeURIComponent(handle)}${tab ? `?tab=${tab}` : ""}`;

interface Group {
  owner: string;
  org: boolean;
  label: string;
  bots: BotRow[] | null;
  error: string | null;
}

/**
 * Bots in the app (`/app/bots`, docs/code/bots.md §10.2.4): every bot the viewer can use, by owner
 * (their own, then each org's). A row says who it is and what it's doing (the ring), its model,
 * what its turns run on and which setting decided, this month's spend against its budget, its
 * live sessions and when it last did something, and turns it on and off. With none yet, three
 * starting points.
 */
export function BotsList() {
  const who = useWho();
  const { orgs, status: orgStatus } = useOrgs();
  const me = who.handle;
  const inbox = useInbox(who.status === "in");
  const owners = useMemo(() => [...(me ? [{ owner: me, org: false, label: "Yours" }] : []), ...orgs.map((o) => ({ owner: o.name, org: true, label: o.display_name || o.name }))], [me, orgs]);
  const [groups, setGroups] = useState<Group[] | null>(null);
  const [version, setVersion] = useState(0);

  useEffect(() => {
    if (who.status !== "in" || orgStatus === "loading") return;
    let on = true;
    void Promise.all(
      owners.map(async (o): Promise<Group> => {
        try {
          return { ...o, bots: await viewerBots.bots(o.owner), error: null };
        } catch (e) {
          return { ...o, bots: [], error: errorText(e) };
        }
      }),
    ).then((g) => on && setGroups(g));
    return () => {
      on = false;
    };
  }, [owners, who.status, orgStatus, version]);

  // Each bot's record moves with its sessions on its owner's stream (busy, display, why it waits);
  // the list is read again only while a stream is down, and Needs you follows the same streams.
  const live = useBotStream(
    groups ? owners.map((o) => o.owner) : [],
    (ev) => {
      if (ev.type !== "bot") return;
      const nb = ev.bot;
      setGroups((gs) => {
        if (!gs) return gs;
        let changed = false;
        const next = gs.map((g) => {
          if (g.owner.toLowerCase() !== nb.owner.toLowerCase() || !g.bots) return g;
          const shown = g.bots.find((x) => x.id === nb.id);
          if (shown && !newer(shown, nb)) return g;
          changed = true;
          return { ...g, bots: shown ? g.bots.map((x) => (x.id === nb.id ? nb : x)) : [...g.bots, nb] };
        });
        return changed ? next : gs;
      });
    },
    true,
  );
  usePollWhenDown(live || !groups, () => setVersion((v) => v + 1), 60_000);

  const all = groups?.flatMap((g) => g.bots ?? []) ?? [];
  const absent = groups !== null && groups.every((g) => g.bots === null);
  const waiting = inbox.items.length;
  const firstOwner = groups?.find((g) => g.bots !== null && g.org)?.owner ?? me ?? "";

  return (
    <AppShell
      crumb="Bots"
      actions={
        who.status === "in" && !absent ? (
          <>
            <Link href="/app/bots/inbox" className={ghost}>
              Needs you
              {waiting > 0 && <span className="font-mono text-[11px] text-accent tabular-nums">{waiting}</span>}
            </Link>
            <Link href={`/app/bots/settings${firstOwner ? `?owner=${encodeURIComponent(firstOwner)}` : ""}`} className={ghost} aria-label="Bot settings">
              <Settings2 className="size-3.5" />
              <span className="max-sm:hidden">Settings</span>
            </Link>
            <Link href="/app/bots/new" className={solid}>
              <Plus className="size-3.5" />
              New bot
            </Link>
          </>
        ) : undefined
      }
    >
      <div className="mx-auto max-w-5xl space-y-8">
        <header className="space-y-1.5">
          <h1 className={H1}>Bots</h1>
          <p className={`${LEAD} max-w-[60ch]`}>Teammates people mention on pull requests and issues, hand issues to, and ask for reviews. Each works on its own branch and asks before it does anything it can&apos;t undo.</p>
        </header>
        {who.status === "out" ? (
          <div className={`${sheet} px-6 py-8 text-[13px] text-muted`}>Sign in to see the bots you can use.</div>
        ) : groups === null ? (
          <Rows n={4} />
        ) : absent ? (
          <NoBotsHere />
        ) : all.length === 0 && groups.every((g) => !g.error) ? (
          <Empty owner={firstOwner} />
        ) : (
          groups
            .filter((g) => g.bots !== null && (g.bots.length > 0 || g.error))
            .map((g) =>
              g.error ? (
                <Failed key={g.owner} what={`${g.label}'s bots`} error={g.error} onRetry={() => setVersion((v) => v + 1)} />
              ) : (
                <OwnerGroup key={g.owner} group={g} viewer={me} onChanged={() => setVersion((v) => v + 1)} />
              ),
            )
        )}
      </div>
    </AppShell>
  );
}

function OwnerGroup({ group: g, viewer, onChanged }: { group: Group; viewer: string | null; onChanged: () => void }) {
  const ctx = useOwnerContext(g.owner, g.org);
  const bots = g.bots ?? [];
  // What the rows say is live: a paused, stopped or held bot's waiting sessions aren't.
  const live = ctx?.settings.estop ? 0 : bots.reduce((n, b) => n + (b.state === "active" && !b.estop && !b.waiting ? b.busy : 0), 0);
  return (
    <section>
      <div className="mb-2.5 flex items-baseline justify-between gap-3 px-1">
        <h2 className="flex items-baseline gap-2 text-[13px] font-medium">
          {g.label}
          {g.org && <span className="font-mono text-[11.5px] text-subtle">{g.owner}</span>}
        </h2>
        <span className="flex items-center gap-3 text-[12px] text-subtle">
          {ctx?.settings.estop && <Tag tone="danger">Stopped</Tag>}
          <span className="tabular-nums">
            {bots.length} {bots.length === 1 ? "bot" : "bots"}
            {live > 0 && ` · ${live} live`}
          </span>
          <Link href={`/app/bots/settings?owner=${encodeURIComponent(g.owner)}`} className="text-muted hover:text-fg">
            Settings
          </Link>
        </span>
      </div>
      <div className={`${sheet} overflow-hidden`}>
        <div className="hidden grid-cols-[minmax(0,1fr)_200px_120px_96px_44px] xl:grid-cols-[minmax(0,1fr)_256px_120px_96px_44px] items-center gap-4 border-b border-line px-4 py-2 text-[11px] font-medium text-subtle lg:grid">
          <span>Bot</span>
          <span>Runs on</span>
          <span>This month</span>
          <span className="text-right">Last active</span>
          <span className="sr-only">On</span>
        </div>
        <ul className="divide-y divide-line">
          {bots.map((b) => (
            <Row key={b.id} bot={b} ctx={ctx} viewer={viewer} onChanged={onChanged} />
          ))}
        </ul>
      </div>
    </section>
  );
}

function Row({ bot: initial, ctx, viewer, onChanged }: { bot: BotRow; ctx: ReturnType<typeof useOwnerContext>; viewer: string | null; onChanged: () => void }) {
  const [b, setB] = useState(initial);
  useEffect(() => setB(initial), [initial]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const now = useNow(false, Math.floor(Date.now() / 1000));
  const decision = predict(b, ctx, viewer);
  const on = b.state === "active";
  const display = b.estop || ctx?.settings.estop ? "blocked" : b.display;
  // Pausing and resuming are an admin's, and a personal bot's person's.
  const admin = !!ctx?.options?.manage || (b.personal && !!viewer && b.owner_user === viewer);
  const limit = budgetOf(b, decision?.kind === "run" && decision.credential.mode === "endpoint");
  const budget = limit?.usd ?? null;
  const spent = b.usd_month ?? 0;
  const pct = budget ? Math.min(100, (spent / budget) * 100) : 0;
  const why = b.waiting && !b.estop && !ctx?.settings.estop && on ? heldWhy(b.waiting, b.handle) : null;
  // Held on its budget: the server's words say so; with none read yet, a spent budget on a key does.
  const monthSpent = !!budget && spent >= budget;
  const raise = why ? why.raise : monthSpent && b.busy > 0;
  const again = againLine(why, now);
  const href = botAppHref(b.owner, b.handle);
  const toggle = async (v: boolean) => {
    setBusy(true);
    setError(null);
    const was = b;
    setB({ ...b, state: v ? "active" : "paused" });
    try {
      setB(await (v ? viewerBots.resume(b.owner, b.handle) : viewerBots.pause(b.owner, b.handle)).then((n) => ({ ...b, ...n })));
      onChanged();
    } catch (e) {
      setB(was);
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <li className="group relative grid grid-cols-[minmax(0,1fr)_auto] items-center gap-x-4 gap-y-2 px-4 py-3 transition-colors duration-150 hover:bg-fg/[0.025] lg:grid-cols-[minmax(0,1fr)_200px_120px_96px_44px] xl:grid-cols-[minmax(0,1fr)_256px_120px_96px_44px]">
      <Link href={href} className="flex min-w-0 items-center gap-3 outline-none after:absolute after:inset-0 focus-visible:after:rounded-lg focus-visible:after:ring-2 focus-visible:after:ring-accent/70">
        <BotAvatar owner={b.owner} handle={b.handle} avatar={b.avatar} size={34} state={display === "done" ? undefined : display} />
        <span className="min-w-0">
          <span className="flex min-w-0 items-baseline gap-2">
            <span className={`truncate text-[13.5px] font-medium ${on ? "" : "text-muted"}`}>{b.display_name}</span>
            <span className="truncate font-mono text-[12px] text-subtle">@{b.handle}</span>
            {b.personal && <Tag>{b.owner_user === viewer ? "Yours" : `@${b.owner_user}'s`}</Tag>}
            {b.can_lead && <Tag>Lead</Tag>}
          </span>
          <span className="mt-0.5 flex min-w-0 items-center gap-2 text-[12px] text-muted">
            {b.estop || ctx?.settings.estop ? (
              <span className="text-danger">Stopped</span>
            ) : !on ? (
              <span>Paused</span>
            ) : why ? (
              <span className="truncate" title={why.text + again}>
                On hold: {why.text.charAt(0).toLowerCase() + why.text.slice(1)}
                {again}
              </span>
            ) : b.busy > 0 ? (
              <StateGlyph state={display} label={`${b.busy} live`} />
            ) : (
              <span className="truncate">{b.role}</span>
            )}
            <span aria-hidden className="text-line-3">
              ·
            </span>
            <span className="shrink-0 truncate text-subtle">{modelName(b.model, b.provider)}</span>
          </span>
        </span>
      </Link>
      <span className="relative z-10 col-span-2 flex min-w-0 lg:col-span-1">
        {raise ? (
          // Spent only when the month's is: a hold can be on a session's or a goal's budget, before
          // anything is spent (the next turn's estimate is over it); the row's line says which.
          <Link
            href={budgetHref(b.owner, b.handle)}
            title={why?.text}
            className={`inline-flex h-[22px] max-w-full min-w-0 items-center rounded-md border px-1.5 text-[11.5px] transition-colors duration-150 ${monthSpent ? "border-danger/40 text-danger hover:bg-danger/[0.08]" : "border-line-2 text-muted hover:bg-fg/[0.06] hover:text-fg"}`}
          >
            <span className="truncate">{monthSpent ? "Budget spent · Raise the budget" : "Waits on a budget · Raise it"}</span>
          </Link>
        ) : decision && decision.kind !== "run" ? (
          <span title={decisionLine(decision)} className="inline-flex h-[22px] max-w-full min-w-0 items-center rounded-md border border-dashed border-line px-1.5 text-[11.5px] text-subtle">
            <span className="truncate">{decision.kind === "hold" && decision.reason === "paused" ? "waits while paused" : decision.kind === "ask" ? `asks @${decision.person} whose plan` : decisionLine(decision)}</span>
          </span>
        ) : (
          <RunsOn credential={decision?.kind === "run" ? decision.credential : null} home={decision?.kind === "run" ? b.home : null} handle={b.handle} org={!!ctx?.org} />
        )}
      </span>
      <span className="hidden min-w-0 text-[12px] lg:block" title={budget ? `${usd(spent)} of ${usd(budget)} this month${limit?.fallback ? " (the default on a key)" : ""}` : "Plans cost nothing per turn"}>
        <span className="font-mono tabular-nums">{usd(spent)}</span>
        {budget ? <span className="text-subtle"> / {usd(budget)}</span> : <span className="text-subtle"> · on plans</span>}
        {budget ? (
          <span className="mt-1 block h-[3px] overflow-hidden rounded-full bg-line">
            <span className={`block h-full rounded-full transition-[width] duration-500 ease-out motion-reduce:transition-none ${pct >= 100 ? "bg-danger" : pct >= 80 ? "bg-fg/70" : "bg-fg/35"}`} style={{ width: `${pct}%` }} />
          </span>
        ) : null}
      </span>
      <span className="hidden text-right text-[12px] text-subtle tabular-nums lg:block">{b.last_activity ? ago(b.last_activity, now) : "Never"}</span>
      <span className="relative z-10 col-start-2 row-start-1 flex justify-end lg:col-start-auto lg:row-start-auto">
        <span title={admin ? undefined : b.personal ? `Only @${b.owner_user} or an admin pauses or resumes it.` : "Only an admin pauses or resumes it."}>
          <Switch checked={on} disabled={busy || b.estop || !admin} onChange={(v) => void toggle(v)} aria-label={`@${b.handle} takes work`} />
        </span>
      </span>
      {error && <p className="col-span-full text-[12px] text-danger">{error}</p>}
    </li>
  );
}

function Empty({ owner }: { owner: string }) {
  return (
    <div className={`${sheet} overflow-hidden`}>
      <div className="flex flex-col items-center px-6 pt-10 pb-6 text-center">
        <BotAvatar owner={owner || "you"} handle="first" avatar={{ kind: "generated", seed: "first-bot" }} size={96} />
        <p className="mt-5 text-[15px] font-semibold tracking-[-0.02em]">Make your first bot</p>
        <p className="mx-auto mt-1.5 max-w-md text-[13px] leading-relaxed text-pretty text-muted">Your bots will be listed here, with what each is doing. Start from one of these or from nothing; once it&apos;s made, you can try it in a test chat.</p>
      </div>
      <ul className="grid gap-px border-t border-line bg-line sm:grid-cols-3">
        {TEMPLATES.map((t) => {
          const Icon = TEMPLATE_ICON[t.id as keyof typeof TEMPLATE_ICON] ?? Eye;
          return (
            <li key={t.id} className="bg-sheet">
              <Link href={`/app/bots/new?template=${t.id}${owner ? `&owner=${encodeURIComponent(owner)}` : ""}`} className="group flex h-full flex-col gap-2 px-5 py-5 transition-colors duration-150 hover:bg-fg/[0.025]">
                <span className="grid size-8 place-items-center rounded-lg border border-line-2 text-muted transition-colors group-hover:text-fg">
                  <Icon className="size-4" />
                </span>
                <span className="text-[13.5px] font-medium">{t.name}</span>
                <span className="text-[12.5px] leading-snug text-muted">{t.pitch}</span>
                <span className="mt-auto inline-flex items-center gap-1 pt-2 text-[12px] text-subtle transition-colors group-hover:text-fg">
                  Start from this
                  <ArrowRight className="size-3.5 transition-transform duration-150 group-hover:translate-x-0.5 motion-reduce:transition-none" />
                </span>
              </Link>
            </li>
          );
        })}
      </ul>
      <div className="border-t border-line px-6 py-3 text-center">
        <Link href={`/app/bots/new${owner ? `?owner=${encodeURIComponent(owner)}` : ""}`} className="text-[12.5px] text-muted hover:text-fg">
          Or start from nothing
        </Link>
      </div>
    </div>
  );
}
