import { memo, useEffect, useRef, useState } from "react";
import { ChevronRight, UnfoldVertical } from "lucide-react";
import { TraceWaterfall } from "@/components/apps/metrics";
import { appsApi, formatMs, type AccessLine } from "@/lib/apps-api";
import { noticeFailed, showNotice } from "@/lib/notice";
import { Button } from "../states";
import type { Desk } from "./desk";
import { isBad, type Entry } from "./log-model";
import { titleOf, type Crash } from "./model";
import { dayOf, envName, whole } from "./words";

/** Drawn at first, and with each "Earlier". */
const some = 500;
const clock = new Intl.DateTimeFormat("en-US", { hour: "2-digit", minute: "2-digit", second: "2-digit", hourCycle: "h23" });
/** What roll says when it answered itself. */
const BY: Record<NonNullable<AccessLine["by"]>, string> = {
  allow_list: "Turned away: its address isn't let in",
  firewall: "Turned away by a rule of the firewall",
  rate_limit: "Turned away: too many requests",
  private: "Turned away: only people who are let in",
  maintenance: "Answered with the maintenance page",
  wake: "It didn't wake in time",
  capped: "The project reached its spending limit",
  paused: "It's paused",
  not_deployed: "Nothing was deployed yet",
  moving: "It was being moved",
  unavailable: "Nothing running could answer",
};

type Rows = { desk: Desk; entries: readonly Entry[]; /** From more than one deployment. */ several: boolean; crash?: Crash; /** From more than one instance. */ many: boolean; older: boolean; asking: boolean; earlier: () => Promise<void>; /** What stands around a line, where only some of them are here. */ around?: (t: number) => void };
export function Rows({ desk, entries, several, crash, many, older, asking, earlier, around }: Rows) {
  const [pages, setPages] = useState(1);
  const latest = useRef(desk);
  const near = useRef(around);
  useEffect(() => {
    latest.current = desk;
    near.current = around;
  });
  const shown = entries.slice(0, some * pages);
  const all = desk.app.deploys.value ?? [];
  // Why it ended is most likely in the last thing that went wrong before it.
  const cause = crash && entries.find((e) => !e.ended && isBad(e) && e.more.length)?.key;
  const rest = entries.length - shown.length;
  return (
    <>
      <ul>
        {shown.map((e, i) => {
          const before = shown[i - 1];
          const day = dayOf(e.line.t);
          const newDay = before ? day !== dayOf(before.line.t) : day !== "Today";
          const other = several && !!e.line.deployment && e.line.deployment !== before?.line.deployment;
          const of = other && all.find((d) => d.id === e.line.deployment);
          return (
            <Row
              key={e.key}
              entry={e}
              over={[newDay && day, of && titleOf(of, all).title].filter(Boolean).join(", ") || undefined}
              many={many}
              opened={e.key === cause}
              desk={latest}
              around={around && near}
            />
          );
        })}
      </ul>
      {(rest > 0 || older) && (
        <div className="ap-earlier">
          <Button
            disabled={asking}
            onClick={() => {
              setPages((n) => n + 1);
              if (rest < some && older) void earlier();
            }}
          >
            {asking ? "One moment…" : "Earlier"}
          </Button>
        </div>
      )}
    </>
  );
}

type RowProps = { entry: Entry; /** Said over it: another day, another deployment. */ over?: string; many: boolean; opened: boolean; desk: { current: Desk }; around?: { current: Rows["around"] } };
const Row = memo(
  function Row({ entry: e, over, many, opened, desk, around }: RowProps) {
    const [open, setOpen] = useState(opened);
    const { line, more, request } = e;
    const tone = isBad(e) ? "bad" : line.level === "warn" ? "warn" : line.stream === "system" ? "roll" : undefined;
    // Most say it in their first words.
    const warns = tone === "warn" && !/\bwarn/i.test(line.text.slice(0, 40));
    const body = request ? <Asked r={request} /> : <span className="ap-text">{line.text}</span>;
    return (
      <li data-tone={tone} data-ended={e.ended || undefined}>
        {over && <h3>{over}</h3>}
        <div>
          <time dateTime={new Date(line.t).toISOString()} title={whole(line.t)}>
            {clock.format(line.t)}
          </time>
          {many && (
            <i title={line.instance ?? undefined}>{line.instance?.replace(/^ins_/, "").slice(0, 5)}</i>
          )}
          {warns && <em className="ap-warns">warning</em>}
          {more.length || request ? (
            <button type="button" aria-expanded={open} onClick={() => !getSelection()?.toString() && setOpen(!open)}>
              {body}
              {!open && more.length > 0 && <small>{more.length === 1 ? "1 more line" : `${more.length} more lines`}</small>}
              <ChevronRight />
            </button>
          ) : (
            body
          )}
          {around && (
            <button type="button" className="ap-around" title="The lines around it" aria-label="The lines around it" onClick={() => around.current?.(line.t)}>
              <UnfoldVertical />
            </button>
          )}
        </div>
        {open && more.length > 0 && <pre>{more.map((m) => m.text).join("\n")}</pre>}
        {open && request && <Request r={request} entry={e} desk={desk.current} />}
      </li>
    );
  },
  (a, b) => a.entry.key === b.entry.key && a.entry.more.length === b.entry.more.length && a.over === b.over && a.many === b.many && a.opened === b.opened && a.around === b.around,
);

function Asked({ r }: { r: AccessLine }) {
  return (
    <span className="ap-asked">
      <b>{r.status}</b>
      <span>{r.method}</span>
      <span>{r.path}</span>
      <small>{formatMs(r.ms)}</small>
    </span>
  );
}

/** One request, opened: who asked, what answered, and what can be done about it. */
function Request({ r, entry, desk }: { r: AccessLine; entry: Entry; desk: Desk }) {
  const { app, go, rights } = desk;
  const [trace, setTrace] = useState(false);
  const all = app.deploys.value ?? [];
  const of = all.find((d) => d.id === entry.line.deployment);
  const facts = (
    [
      ["Why", r.by && BY[r.by]],
      ["Asked by", r.ip],
      ["With", r.ua],
      ["At", r.host],
      ["Answered by", [of && titleOf(of, all).title, r.instance].filter(Boolean).join(", ")],
      ["Waited", r.waited_ms ? `${formatMs(r.waited_ms)}${r.cold ? ", while it woke" : ""}` : r.cold ? "While it woke" : undefined],
      ["Request", r.request_id],
    ] as const
  ).filter((f): f is [(typeof f)[0], string] => !!f[1]);
  return (
    <div className="ap-request">
      <dl>
        {facts.map(([name, value]) => (
          <div key={name}>
            <dt>{name}</dt>
            <dd>{value}</dd>
          </div>
        ))}
      </dl>
      {trace && r.trace && <TraceWaterfall service={app.id} env={app.name} trace={r.trace} />}
      <div className="ap-line">
        {!r.by && <Button onClick={() => go({ show: null, only: null, item: entry.line.deployment, instance: r.instance, end: String(entry.line.t + r.ms + 1000) })}>What it printed then</Button>}
        {r.trace && <Button onClick={() => setTrace(!trace)}>{trace ? "Hide where the time went" : "Where the time went"}</Button>}
        {r.ip && rights.deploy && <Button onClick={() => void block(app.id, app.name, r.ip!, app.again)}>Block this address</Button>}
      </div>
    </div>
  );
}

/** Turns an address away from now on, before every other rule. */
async function block(id: string, env: string, ip: string, again: () => Promise<unknown>) {
  try {
    const { firewall: rules = [] } = await appsApi.environment(id, env);
    // Addresses are kept as networks.
    const as = [ip, `${ip}/32`, `${ip}/128`];
    if (rules.some((r) => r.action === "deny" && r.ips?.some((n) => as.includes(n)) && !r.path && !r.methods?.length)) return showNotice({ text: `${ip} is blocked already.` });
    await appsApi.putEnvironment(id, env, { firewall: [{ action: "deny", ips: [ip] }, ...rules] });
    void again();
    showNotice({ text: `${ip} is blocked in ${envName(env)}.`, action: { label: "Undo", run: () => void appsApi.putEnvironment(id, env, { firewall: rules }).then(again, (e) => noticeFailed(`Couldn't unblock ${ip}`, e)) } });
  } catch (e) {
    noticeFailed(`Couldn't block ${ip}`, e);
  }
}
