import type { ReactNode } from "react";
import { ChevronRight } from "lucide-react";
import { formatCount } from "@/lib/format-count";
import { Unreachable } from "@/lib/roll-api";
import { usePageAddress, type Change } from "../address";
import { as, Chart, type Reading } from "../chart";
import { useOpenCard } from "../open";
import { Button } from "../states";
import { failing, over, room, spans, strip, useDays, useMade, usePaused, useQueues, useTasks, type Fn, type Run, type Span } from "./data";
import { lasted, nameOf, oftenOf, said, since, startOf, stopOf, tookOf, until, when, whyOf } from "./words";

/** The server's answer is a second's; a step here is a day. */
export const daily = (key: string, name: string, how: Omit<Reading, "key" | "name"> = as.count): Reading => ({ key, name, ...how, steps: true, from: (at) => Math.round((at(key) ?? 0) * 86_400) });
const readings: readonly Reading[] = [daily("runs", "Runs a day"), daily("steps", "Steps a day"), daily("events", "Events a day"), daily("messages", "Messages a day")];

/** A link to somewhere on this page that a click follows at once. */
export function To({ change, children, ...rest }: { change: Change } & Omit<React.ComponentProps<"a">, "href" | "onClick">) {
  const { go, link } = usePageAddress();
  return (
    <a
      {...rest}
      href={link(change)}
      onClick={(e) => {
        if (e.metaKey || e.ctrlKey || e.shiftKey) return;
        e.preventDefault();
        go(change);
      }}
    >
      {children}
    </a>
  );
}
export const Title = ({ name, count, all }: { name: string; count?: number; all?: Change }) => (
  <div className="tk-title">
    <h2>
      {name}
      {!!count && <small>{formatCount(count)}</small>}
    </h2>
    {all && (
      <To className="rp-place" change={all}>
        All
        <ChevronRight />
      </To>
    )}
  </div>
);
export const Quiet = ({ children }: { children: ReactNode }) => <p className="tk-quiet tk-none">{children}</p>;
export const unread = (e: Error) => (e instanceof Unreachable ? "Can't reach roll." : `Couldn't read them. ${whyOf(e)}`);

export function Overview() {
  const { base, fns } = useTasks();
  const { card } = useOpenCard();
  const { asked, go } = usePageAddress();
  const made = useMade(card.ref);
  // Only those it's old enough for: more than the one before would show.
  const all = Object.keys(spans) as Span[];
  const ranges = all.filter((s, i) => i < 2 || (made && Date.now() / 1000 - made > spans[all[i - 1]] * 86_400));
  const span = ranges.find((s) => s === asked.range) ?? "30d";
  const days = useDays(base, span, made);
  // Somebody who only sends messages has nothing to see in runs.
  const quiet = days.value && !days.value.totals.runs && !!days.value.totals.messages;
  return (
    <div className="tk">
      <div className="tk-top">
        <span />
        <div className="rc-ranges" role="group" aria-label="Range">
          {ranges.map((s) => (
            <button key={s} aria-pressed={s === span} onClick={() => go({ range: s === "30d" ? null : s, at: null })}>
              {s}
            </button>
          ))}
        </div>
      </div>
      <Chart of={days} readings={quiet ? readings.toReversed() : readings} metric={asked.metric} pick={(metric) => go({ metric }, true)} since={made} />
      <div className="tk-both">
        {fns.length ? <Functions /> : <Queues />}
        <Next />
      </div>
    </div>
  );
}

/** Its last runs, the newest at the right: how each went, and by its height how long it took. */
export function Strip({ runs }: { runs: readonly Run[] }) {
  const some = runs.slice(0, strip).toReversed();
  const took = some.map((r) => Math.sqrt(tookOf(r) ?? 0));
  const most = Math.max(1, ...took);
  const bad = some.filter((r) => r.status === "failed").length;
  return (
    <span className="tk-strip" role="img" aria-label={`Its last ${some.length > 1 ? `${some.length} runs` : "run"}, ${bad || "none"} failed`}>
      {some.map((r, i) => (
        <i key={r.id} data-is={r.status} style={{ height: `${over(r) ? 24 + (took[i] / most) * 76 : 100}%` }} title={`${said[r.status]}, ${when(r.at)}${over(r) && r.began ? `, ${lasted(tookOf(r)!)}` : ""}`} />
      ))}
    </span>
  );
}

function Functions() {
  const { fns, latest } = useTasks();
  const known = latest.value;
  const of = new Map(fns.map((f) => [f.id, f]));
  const rows = (known?.first ?? fns.map((f) => f.id)).flatMap((id) => of.get(id) ?? []).slice(0, fns.length > room + 1 ? room : room + 1);
  return (
    <section>
      <Title name="Functions" count={fns.length} all={{ place: "functions" }} />
      <ul className="tk-rows">
        {rows.map((f) => (
          <Row key={f.id} fn={f} runs={known?.of[f.id]} heard={!!known} />
        ))}
      </ul>
      {latest.error && <Quiet>{latest.error instanceof Unreachable ? "Can't reach roll. This is what was known last." : `Couldn't read their runs. ${whyOf(latest.error)}`}</Quiet>}
    </section>
  );
}

function Row({ fn, runs = [], heard }: { fn: Fn; runs?: readonly Run[]; heard: boolean }) {
  const { go } = usePageAddress();
  const ill = failing(fn);
  const [last] = runs;
  const paused = usePaused()(fn);
  return (
    <li>
      <To className="tk-fn" change={{ place: "runs", of: fn.id, show: ill ? "failed" : null }}>
        <strong>{fn.id}</strong>
        <span data-bad={ill ? "" : undefined}>{ill ? stopOf(ill.stopped) : startOf(fn)}</span>
      </To>
      <Strip runs={runs} />
      {ill ? (
        <Button onClick={() => go({ place: "runs", item: ill.id })}>See the run</Button>
      ) : (
        <em>{paused ? "Paused" : !last ? (heard ? "No runs yet" : "") : over(last) ? since(last.at) : last.status === "waiting" ? "Waiting" : said[last.status]}</em>
      )}
    </li>
  );
}

function Next() {
  const { schedules } = useTasks();
  const soon = (schedules.value ?? [])
    .filter((s) => !s.paused && s.next)
    .sort((a, b) => a.next! - b.next!)
    .slice(0, room);
  return (
    <section>
      <Title name="Next up" all={schedules.value?.length ? { place: "schedules" } : undefined} />
      {soon.length ? (
        <ol className="tk-next">
          {soon.map((s) => (
            <li key={s.id}>
              <To change={{ place: "schedules", item: s.id }}>
                <time>{when(s.next!).split(", ").pop()}</time>
                <span>
                  <strong>{nameOf(s)}</strong>
                  <span>{oftenOf(s.cron, s.tz)}</span>
                </span>
                <em>{until(s.next!)}</em>
              </To>
            </li>
          ))}
        </ol>
      ) : (
        <Quiet>{schedules.value ? (schedules.value.length ? "Every schedule is paused." : "Nothing is scheduled.") : schedules.error ? unread(schedules.error) : ""}</Quiet>
      )}
    </section>
  );
}

/** What stands in the functions' place where there are none. */
function Queues() {
  const { base } = useTasks();
  const queues = useQueues(base);
  return (
    <section>
      <Title name="Queues" count={queues.value?.length} all={{ place: "messages" }} />
      {queues.value?.length ? (
        <ul className="tk-rows">
          {queues.value.slice(0, room).map((q) => (
            <li key={q.name}>
              <To className="tk-fn" change={{ place: "messages", queue: q.name }}>
                <strong>{q.name}</strong>
                <span>{q.parallelism ? `${q.parallelism} at once` : "As many at once as come"}</span>
              </To>
              <em>{q.paused ? "Paused" : q.stats ? `${formatCount(q.stats.ready + q.stats.scheduled)} waiting` : ""}</em>
            </li>
          ))}
        </ul>
      ) : (
        <Quiet>{queues.value ? "Messages go out as they come, without a queue." : queues.error ? unread(queues.error) : ""}</Quiet>
      )}
    </section>
  );
}
