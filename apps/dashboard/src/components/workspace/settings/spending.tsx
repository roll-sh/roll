import { useRef, useState, type ReactNode } from "react";
import { ChevronLeft, ChevronRight, CircleAlert } from "lucide-react";
import { appLogo } from "@/lib/app-logo";
import { appsApi, type NotifyTarget, type ProjectUsage, type Service, type SpendLimits, type UsageRow } from "@/lib/apps-api";
import { saving, setKnown, useKnown } from "@/lib/known";
import { toDo } from "@/lib/reauth";
import { moneyOf, without } from "@/lib/home-money";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { metered, resourceKey } from "@/lib/workspace-resources";
import { loadSpend, refreshInventory, useWorkspace } from "@/lib/workspace-store";
import type { Address } from "../../resource/address";
import { Face } from "../../resource/face";
import { Amount, Line, Lines, Meter, Refused, Setting, type Refusal } from "../../resource/settings";
import { Is, Unread } from "../../resource/service/settings-parts";
import { envName, sentence } from "../../resource/service/words";
import { money, monthBy } from "../../resource/spend";
import { nameOf } from "./news";
import { pathOf as newsOf } from "./notifications";
import { openSettings } from "./open";
import { Asks, type Of } from "./parts";
import { few } from "./words";

type Limits = Pick<SpendLimits, "alert_usd" | "hard_usd">;
const at = (project: string) => `/v1/apps/projects/${encodeURIComponent(project)}`;
const thisMonth = () => new Date().toISOString().slice(0, 7);
const long = new Intl.DateTimeFormat("en-US", { month: "long", timeZone: "UTC" });
const named = (month: string) => long.format(new Date(month + "-01T00:00:00Z"));
/** "$50", and "$7.50" where there are cents. */
const amount = (n: number) => money(n).replace(/\.00$/, "");

/** What an app cost, and which of its environments. */
export type Cost = { id: string; name: string; usd: number; parts: string[] };
/** The most costly first. An app's previews are one, and so are the apps that were deleted. */
export function costsOf(rows: readonly UsageRow[]): Cost[] {
  const all = new Map<string, UsageRow[]>();
  for (const r of rows) if (r.usd > 0) all.set(r.service ?? "", [...(all.get(r.service ?? "") ?? []), r]);
  return [...all]
    .map(([id, of]) => {
      const name = (r: UsageRow) => (r.previews ? "Previews" : envName(r.environment ?? ""));
      return { id, name: of[0].name ?? "Deleted apps", usd: of.reduce((n, r) => n + r.usd, 0), parts: !id ? [] : of.length === 1 ? [name(of[0])] : of.map((r) => `${name(r)} ${money(r.usd)}`) };
    })
    .sort((a, b) => b.usd - a.usd);
}

/** Whether anything besides its apps has a bill. */
export const costsMore = (project: WorkspaceProject) => project.resources.some((r) => r.kind !== "service" && metered(r.kind));

type SpendingProps = Of & { address: Address; services?: readonly Service[]; /** It has apps, and they may be read. */ runs?: boolean };
/** What the project cost, what its apps did of that, and what may happen when that gets too much. */
export function Spending({ project, may, kept, address, services = [], runs = true }: SpendingProps) {
  const path = at(project.id) + "/limits";
  const limits = useKnown<SpendLimits>(runs ? path : null, { every: 30_000 });
  const l = limits.value;
  /** An earlier month that's looked at. What's set is about this one, so it isn't under that. */
  const [asked, pick] = useState<string>();
  if (!runs) return <Whole project={project} />;
  return (
    <>
      {l?.account?.capped ? (
        <p className="ps-stopped" role="status">
          <CircleAlert />
          {l.account.limit_usd == null
            ? "Its apps are stopped: this account's plan covers no more this month. It reached its spend cap, or an invoice isn't paid. Billing says which."
            : `Its apps are stopped: this account's projects used all of the ${amount(l.account.limit_usd)} its apps have a month. They start again in ${named(monthBy(thisMonth(), 1))}.`}
        </p>
      ) : l?.capped ? (
        <p className="ps-stopped" role="status">
          <CircleAlert />
          {`Its apps are stopped: they reached ${amount(l.hard_usd ?? l.month_usd)} this month. They start again in ${named(monthBy(thisMonth(), 1))}, or once ${may ? "you raise" : "an admin raises"} it.`}
        </p>
      ) : null}
      {costsMore(project) && <Whole project={project} capped={l?.capped || l?.account?.capped} />}
      <Month project={project} address={address} services={services} limit={l?.hard_usd ?? null} capped={l?.capped || l?.account?.capped} asked={asked} pick={pick} />
      {!asked && l?.account?.limit_usd != null && (
        <Setting
          name="Every project's apps"
          hint={`One person's apps, and those of the Free organisations they made, have ${amount(l.account.limit_usd)} a month together. Once that's used, they stop until ${named(monthBy(thisMonth(), 1))}.`}
          control={
            <span className="ps-sum">
              <b>{money(l.account.month_usd)}</b> of {amount(l.account.limit_usd)}
            </span>
          }
        />
      )}
      {asked ? null : l ? <Bounds project={project} may={may} kept={kept} address={address} path={path} l={l} /> : limits.error ? <Unread name="Limits" again={() => void limits.again()} /> : [<Setting key="tell" name="Tell people at" />, <Setting key="stop" name="Stop at" />]}
    </>
  );
}

/** `capped`: its apps are stopped and cost next to nothing until next month, so the rate so far says nothing about its end. */
type Capped = { capped?: boolean };
/** What everything in it cost this month: the same figure as on Home. */
function Whole({ project, capped }: { project: WorkspaceProject } & Capped) {
  const ws = useWorkspace();
  const m = moneyOf(ws, project);
  if (m === "lost") return <Unread name="This month so far" again={() => void loadSpend(true)} />;
  const [failed, theirs] = without(m?.unread ?? [], ws.refused);
  return (
    <Setting
      name="This month so far"
      hint={
        m &&
        (m.unread.length
          ? [failed.length && `What ${few(failed)} cost couldn't be read, so it isn't in this.`, theirs.length && `Without ${few(theirs)}. Only the people who run this roll see what ${theirs.length > 1 ? "they cost" : "it costs"}.`].filter(Boolean).join(" ")
          : !m.cents
            ? project.resources.some((r) => ws.spend.get(resourceKey(r)))
              ? "Less than a cent."
              : "Nothing has cost anything yet."
            : `What's in the project now. What was deleted isn't in this.${!capped && m.ends !== null && m.ends > m.cents ? ` About ${money(m.ends / 100)} by the end of the month.` : ""}`)
      }
      control={
        <span className="ps-sum" aria-busy={!m}>
          <b>{m ? money(m.cents / 100) : ""}</b>
        </span>
      }
    />
  );
}

const most = 8;
type MonthProps = Pick<SpendingProps, "project" | "address"> & Capped & { services: readonly Service[]; limit: number | null; asked: string | undefined; pick: (month: string | undefined) => void };
function Month({ project, address, services, limit, capped, asked, pick }: MonthProps) {
  const [every, all] = useState(false);
  const now = thisMonth();
  const month = asked ?? now;
  const heard = useKnown<ProjectUsage>(`${at(project.id)}/usage${asked ? `?month=${asked}` : ""}`, { every: asked ? 0 : 60_000 });
  // The month before stays, faded, until the one that was asked for is here.
  const last = useRef<ProjectUsage>(undefined);
  if (heard.value) last.current = heard.value;
  const u = heard.value ?? (heard.error ? undefined : last.current);
  const old = !heard.value;
  // An app that came from another project brought its months along.
  const first = new Date(Math.min(project.created_at, ...services.map((s) => s.created_at))).toISOString().slice(0, 7);
  const costs = u ? costsOf(u.rows) : [];
  const more = every ? 0 : Math.max(0, costs.length - most);
  const shown = more > 1 ? costs.slice(0, most) : costs;
  const of = new Map(services.map((s) => [s.id, s]));
  const others = costsMore(project);
  const name = (
    <span className="ps-month">
      {others ? `Its apps, ${named(month)}` : named(month)}
      {first < now && (
        <>
          <button type="button" aria-label="The month before" disabled={month <= first} onClick={() => pick(monthBy(month, -1))}>
            <ChevronLeft />
          </button>
          <button type="button" aria-label="The month after" disabled={!asked} onClick={() => pick(monthBy(month, 1) === now ? undefined : monthBy(month, 1))}>
            <ChevronRight />
          </button>
        </>
      )}
    </span>
  );
  if (heard.error && !u) return <Unread name={name} again={() => void heard.again()} />;
  return (
    <Setting
      name={name}
      hint={u && !old && (!capped && u.projected_usd != null && u.projected_usd > u.total_usd ? `About ${money(u.projected_usd)} by the end of the month.` : !costs.length && (asked ? "Nothing ran." : "Nothing has cost anything yet."))}
      control={
        <span className="ps-sum" data-old={old || undefined} aria-busy={old}>
          <b>{u ? money(u.total_usd) : ""}</b>
          {u && !asked && limit != null && ` of ${amount(limit)}`}
        </span>
      }
    >
      {u && (costs.length > 0 || (asked ? others : limit != null)) && (
        <div className="ps-costs" data-old={old || undefined}>
          {!asked && limit != null && <Meter part={u.total_usd / limit} />}
          {shown.length > 0 && (
            <Lines>
              {shown.map((c) => (
                <Line key={c.id}>
                  {of.has(c.id) ? <Face kind="service" logo={appLogo(of.get(c.id)!)} size={18} /> : <i className="ps-none" />}
                  {of.has(c.id) ? (
                    <button type="button" className="ps-goes" onClick={() => address.open("service:" + c.id)}>
                      {c.name}
                    </button>
                  ) : (
                    <b>{c.name}</b>
                  )}
                  <span data-wide>{c.parts.join(", ")}</span>
                  <span className="ls-gap" />
                  <b>{money(c.usd)}</b>
                </Line>
              ))}
            </Lines>
          )}
          {more > 1 && (
            <button type="button" className="ls-button" data-quiet onClick={() => all(true)}>
              Show all {costs.length}
            </button>
          )}
          {others && asked && <p>Only what its apps cost. Databases, buckets and the rest aren't in it.</p>}
        </div>
      )}
    </Setting>
  );
}

/** Where people are told, and where the apps stop. Nothing stops without a question. */
function Bounds({ project, may, kept, address, path, l }: Of & { address: Address; path: string; l: SpendLimits }) {
  const [asks, ask] = useState<number>();
  const news = useKnown<NotifyTarget[]>(newsOf(project.id)).value;
  const { alert_usd: tell, hard_usd: stop, month_usd: spent } = l;
  const next = named(monthBy(thisMonth(), 1));
  /** Both are sent, so the other one is read first: somebody else may have changed it since. */
  const send = async (to: Partial<Limits>) => {
    setKnown<SpendLimits>(path, (now) => ({ ...now, ...to }));
    const now = await saving(path, () =>
      toDo(`Change what ${project.name} may cost`, async () => {
        const { alert_usd, hard_usd } = await appsApi.limits(project.id);
        return appsApi.setLimits(project.id, { alert_usd, hard_usd, ...to });
      }),
    );
    setKnown<SpendLimits>(path, () => now);
    // Its cards say whether they run.
    void refreshInventory();
  };
  const save = (to: Partial<Limits>, say: string, refused: (no: Refusal) => boolean) => {
    const was: Partial<Limits> = "hard_usd" in to ? { hard_usd: stop } : { alert_usd: tell };
    void kept.save(() => send(to), { say, undo: () => send(was), back: () => setKnown<SpendLimits>(path, (now) => ({ ...now, ...was, capped: l.capped })), refused });
  };
  // It's nobody's deploy, so whoever deployed hears nothing.
  const hears = news?.filter((t) => t.events.includes("spend.alert") && t.to !== "author");
  const nobody = hears && !hears.length;
  const who = hears?.length ? few(hears.map((t) => nameOf(t, news).replace("Email to ", "")), 2).replace(/^(the|everybody|admins)\b/, sentence) : "Whoever hears about spending";
  const one = !hears || (hears.length === 1 && (hears[0].kind !== "email" || hears[0].to === "members"));
  return (
    <>
      <Dollars
        name="Tell people at"
        hint={nobody ? "Nobody hears about spending yet." : `${who} ${one ? "hears" : "hear"} of it, once a month.`}
        may={may}
        value={tell}
        wrong={(v) => (stop != null && v > stop ? `That's more than the ${amount(stop)} it stops at.` : undefined)}
        set={(v, refused) => save({ alert_usd: v }, v == null ? "Nobody is told any more" : v <= spent ? "Saved. It's past that already, so people are told now" : `People are told at ${amount(v)}`, refused)}
      >
        {nobody && may && (
          <button type="button" className="ls-button" onClick={() => openSettings(address, "notifications")}>
            Choose who
          </button>
        )}
      </Dollars>
      <Dollars
        name="Stop at"
        hint={stop == null ? "There's no limit. With one, its apps stop once they cost that much in a month." : `Its apps stop then, until ${next} or until this is raised, and visitors see that they're paused. Nothing else in the project stops.`}
        may={may}
        value={stop}
        wrong={(v) => (tell != null && v < tell ? `That's less than the ${amount(tell)} people are told at.` : undefined)}
        set={(v, refused) => {
          // It's stopped already: a lower one changes nothing.
          if (v != null && v <= spent && !l.capped) return ask(v);
          ask(undefined);
          save({ hard_usd: v }, l.capped && (v == null || v > spent) ? "Saved. Its apps start again within half a minute" : v == null ? "There's no limit any more" : `Its apps stop at ${amount(v)}`, refused);
        }}
        asks={
          asks !== undefined &&
          ((done, refused) => (
            <Asks
              label={`Stop at ${amount(asks)}`}
              verb="Stop its apps"
              ends
              rows={[
                ["Now", `It has cost ${money(spent)} this month, so that's reached already.`],
                ["Its apps", "They stop within half a minute, and so does every job that runs. Visitors see that they're paused, and nothing deploys."],
                ["How long", `Until ${next}, or until this is raised.`],
              ]}
              run={async () => {
                save({ hard_usd: asks }, "Saved. Its apps stop within half a minute", refused);
                ask(undefined);
                done();
              }}
              close={() => {
                ask(undefined);
                done();
              }}
            />
          ))
        }
      />
    </>
  );
}

type DollarsProps = {
  name: string;
  hint: ReactNode;
  may: boolean;
  value: number | null;
  /** Why it can't be that much. */
  wrong: (v: number) => string | undefined;
  set: (v: number | null, refused: (no: Refusal) => boolean) => void;
  /** What has to be answered first. `done`: what was typed goes, and what's set is there again. */
  asks?: false | ((done: () => void, refused: (no: Refusal) => boolean) => ReactNode);
  children?: ReactNode;
};
function Dollars({ name, hint, may, value, wrong, set, asks, children }: DollarsProps) {
  const [no, say] = useState<Refusal | string>();
  const [round, again] = useState(0);
  const here = useRef<HTMLSpanElement>(null);
  const refused = (it: Refusal) => (say({ ...it, again: () => (say(undefined), it.again()) }), true);
  const done = () => {
    again((n) => n + 1);
    requestAnimationFrame(() => here.current?.querySelector("input")?.focus({ preventScroll: true }));
  };
  const change = (v: number | null) => {
    const cents = v && Math.max(0.01, Math.round(v * 100) / 100);
    const why = cents == null ? undefined : cents > 1_000_000 ? "At most $1,000,000." : wrong(cents);
    say(why);
    if (why) return;
    if (cents === value) again((n) => n + 1);
    else set(cents, refused);
  };
  const under = asks ? asks(done, refused) : typeof no === "object" ? <Refused {...no} /> : no ? <p className="ps-wrong" role="alert">{no}</p> : children;
  return (
    <Setting
      name={name}
      hint={hint}
      control={
        may ? (
          <span className="ps-dollars" ref={here} onInput={() => typeof no === "string" && say(undefined)}>
            <Amount key={round} label={`${name}, in dollars`} value={value} unit="$" none="Never" onChange={change} />
          </span>
        ) : (
          <Is>{value == null ? "Never" : amount(value)}</Is>
        )
      }
    >
      {under}
    </Setting>
  );
}
