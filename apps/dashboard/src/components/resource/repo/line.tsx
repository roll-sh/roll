import { useEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { Portrait } from "@/components/repo/avatar";
import { BotAvatar } from "@/components/bots/bot-avatar";
import { Link } from "@/components/link";
import type { QueueEntry } from "@/lib/code-api";
import { ago } from "@/lib/time";
import { useViewer } from "@/lib/viewer";
import { Face as Mark } from "../face";
import { clockAt } from "../trace";
import { grouped, type Landing, type Lane } from "./landings";
import { spans, ticksOf, when, type Span } from "./words";

/** Whoever did it: a person's portrait, or the bot's own head. */
export function Who({ name, bot, size = 20 }: { name: string; bot?: Landing["bot"]; size?: number }) {
  return bot?.handle && bot.owner ? <BotAvatar owner={bot.owner} handle={bot.handle} size={size} paused /> : <Portrait name={name} size={size} />;
}
/** Who landed it, inside a sentence: "you" for whoever looks. A push only has the name written in the commit, which proves nobody. */
export function useNames() {
  const viewer = useViewer();
  const me = viewer.status === "signed_in" ? viewer.handle : null;
  const of = (author: string) => (author === me ? "you" : author);
  return { of, landed: (l: Landing) => (l.pull && !l.bot ? of(l.who) : l.who) };
}
/** When it landed. A push says only that it was one: the server doesn't know when it reached main. */
const landed = (l: Landing, now: number, main: string) => (l.exact ? when(l.at, now) : `pushed to ${main}`);
export const landingHref = (ref: string, l: Landing) => (l.pull ? `/${ref}/changes/${l.pull.number}` : `/${ref}/changeset/${l.id}`);

type Props = {
  /** `owner/name`. */
  of: string;
  main: string;
  /** Under main's name: how it does. */
  says: ReactNode;
  landings: readonly Landing[];
  /** Since when main is red, the landing that broke it where that's known, and what fails. */
  red?: { at: number; id?: string; checks: readonly string[] };
  lanes: readonly Lane[];
  /** Where a click on an app goes. */
  appHref: (id: string) => string;
  /** What waits to land; `null` where nothing ever waits. */
  queue: readonly QueueEntry[] | null;
  span: Span;
  /** The right edge (unix seconds), and whether that's now. */
  end: number;
  live: boolean;
};

/**
 * main as a line, with everything that landed on it, and under it each app that's built from it: a landing
 * goes down to the apps it was deployed to, and what an app runs now reaches the edge.
 */
export function Line({ of, main, says, landings, red, lanes, appHref, queue, span, end, live }: Props) {
  const tracks = useRef<HTMLDivElement>(null);
  const [wide, setWide] = useState(900);
  useEffect(() => {
    const el = tracks.current!;
    const watch = new ResizeObserver(() => el.clientWidth && setWide(el.clientWidth));
    watch.observe(el);
    return () => watch.disconnect();
  }, []);
  const [on, point] = useState<string>();

  const range = spans[span];
  const from = end - range;
  // What waits to land stands past now.
  const ahead = queue && live ? Math.max(9, (64 / wide) * 100) : 0;
  const x = (t: number) => Math.min(1, (t - from) / range) * (100 - ahead);
  const faces = span === "24h";
  const names = useNames();
  const seen = useMemo(() => landings.filter((l) => l.at > from && l.at <= end), [landings, from, end]);
  const groups = grouped(seen, (l) => ((l.at - from) / range) * wide * (1 - ahead / 100), faces ? 32 : 10);
  const middle = (g: readonly Landing[]) => (x(g[0].at) + x(g.at(-1)!.at)) / 2;
  const placed = new Map(groups.flatMap((g) => g.map((l) => [l.id, middle(g)] as const)));
  const picked = groups.find((g) => g[0].id === on);
  /** Where a run begins: at its landing when it's of that, at its own time otherwise. */
  const begins = (r: Lane["runs"][number]) => {
    const own = x(r.from);
    const landing = r.straight && r.landing ? placed.get(r.landing.id) : undefined;
    return landing !== undefined && own - landing < 2.5 ? { at: landing, of: r.landing!.id } : { at: Math.max(0, own), of: undefined };
  };
  const down = new Map<string, number[]>();
  lanes.forEach((lane, i) => {
    for (const r of lane.runs) {
      const id = begins(r).of;
      if (id) down.set(id, [...(down.get(id) ?? []), i]);
    }
  });
  // From the landing that broke it: what landed after that landed on a red main.
  const redAt = red && red.at < end ? Math.max(0, (red.id ? placed.get(red.id) : undefined) ?? x(red.at)) : undefined;
  const lit = new Set(picked?.flatMap((l) => down.get(l.id) ?? []));
  const px = (t: number) => (x(t) / 100) * wide;
  const ticks = ticksOf(from, end, span).filter((t) => px(end) - px(t.at) > 40);
  // Where every one of them doesn't fit, every other does.
  const every = ticks.length > 1 ? Math.max(1, Math.ceil(56 / (px(ticks[1].at) - px(ticks[0].at)))) : 1;

  return (
    <div className="rr-line" data-dots={!faces || undefined} data-picked={(picked && lanes.length > 0) || undefined} data-page-drawing style={{ "--apps": lanes.length, "--lane": lanes.length > 8 ? "46px" : lanes.length > 4 ? "56px" : "68px" } as CSSProperties}>
      <div className="rr-lanes">
        <div>
          <strong>{main}</strong>
          <span>{says}</span>
        </div>
        {lanes.map(({ app, runs, failed, unread }, i) => (
          <Link key={app.id} href={appHref(app.id)} data-lit={lit.has(i) || undefined}>
            <Mark kind="service" logo={app.logo} size={22} />
            <span>
              <strong>{app.name}</strong>
              <span>{app.root || "The whole repository"}</span>
            </span>
            {!live ? null : failed[0] && failed[0].at > (runs[0]?.from ?? 0) ? <small data-bad>Deploy failed</small> : runs[0] ? <small title={runs[0].landing?.title}>live {ago(runs[0].from, Date.now() / 1000)}</small> : <small>{app.live || unread ? "" : "Not deployed"}</small>}
          </Link>
        ))}
      </div>
      <div className="rr-tracks" ref={tracks} onPointerLeave={() => point(undefined)}>
        <i className="rr-main-track" style={{ width: 100 - ahead + "%" }} />
        {redAt !== undefined && <i className="rr-main-track" data-red style={{ left: redAt + "%", width: 100 - ahead - redAt + "%" }} />}
        {ahead > 0 && <i className="rr-next-track" style={{ left: 100 - ahead + "%" }} />}
        {lanes.map((lane, i) =>
          lane.runs.map((r, j) => {
            if (r.from > end || (r.to && r.to < from)) return null;
            const at = begins(r).at;
            const next = lane.runs[j - 1];
            const to = next && next.from <= end ? begins(next).at : 100 - ahead;
            return <i key={r.id} className="rr-run" data-live={(live && !j) || undefined} data-lit={picked?.some((l) => l.id === r.landing?.id) || undefined} style={{ "--row": i, left: at + "%", width: Math.max(0, to - at) + "%" } as CSSProperties} />;
          }),
        )}
        {lanes.map((lane, i) => lane.failed.filter((f) => f.at > from && f.at <= end).map((f) => <i key={f.id} className="rr-failed" style={{ "--row": i, left: x(f.at) + "%" } as CSSProperties} />))}
        {groups.toReversed().map((g) => {
          const to = [...new Set(g.flatMap((l) => down.get(l.id) ?? []))];
          const first = g[0];
          const told = g.findLast((l) => l.exact);
          const label = g.length > 1 ? `${g.length} landed${told ? " " + when(told.at, end) : ""}` : `${first.title}, ${names.landed(first)}, ${landed(first, end, main)}`;
          const how = g.some((l) => l.id === red?.id) ? "broke" : redAt !== undefined && first.at >= red!.at ? "after" : undefined;
          return (
            <div key={first.id} className="rr-land" data-red={how} data-lit={on === first.id || undefined} style={{ left: middle(g) + "%" }}>
              {to.length > 0 && <i style={{ "--row": Math.max(...to) } as CSSProperties} />}
              {to.map((i) => (
                <b key={i} style={{ "--row": i } as CSSProperties} />
              ))}
              <Link href={g.length > 1 ? `/${of}/commits` : landingHref(of, first)} aria-label={label} onPointerEnter={() => point(first.id)} onFocus={() => point(first.id)} onBlur={() => point(undefined)}>
                {!faces ? <u data-many={g.length > 1 || undefined} /> : g.length > 1 ? <em>{g.length}</em> : <Who name={first.who} bot={first.bot} size={22} />}
              </Link>
            </div>
          );
        })}
        {ahead > 0 && queue!.slice(0, 3).map((c, i) => (
          <Link key={c.id} href={`/${of}/changes/${c.number}`} className="rr-soon" aria-label={`${c.title}, in the queue`} title={c.title} style={{ left: `calc(${100 - ahead}% + ${24 + i * 16}px)` }}>
            <Who name={c.author} size={22} />
          </Link>
        ))}
        {ahead > 0 && (
          <Link className="rr-queue" href={`/${of}/queue`}>
            {queue!.length ? `${queue!.length} in the queue` : "Queue empty"}
          </Link>
        )}
        {[...ticks.filter((_, i) => (ticks.length - 1 - i) % every === 0), { at: end, says: live ? "Now" : when(end, Date.now() / 1000) }].map((t) => (
          <span key={t.at} className="rr-tick" data-at={t.at === end && !ahead ? "end" : x(t.at) < 5 ? "start" : undefined} style={{ left: x(t.at) + "%" }}>
            {t.says}
          </span>
        ))}
        {picked && <Peek group={picked} red={red} main={main} lanes={lanes} at={middle(picked)} end={end} />}
      </div>
    </div>
  );
}

/** What a mark on the line stands for. */
function Peek({ group, red, main, lanes, at, end }: { group: readonly Landing[]; red: Props["red"]; main: string; lanes: readonly Lane[]; at: number; end: number }) {
  const names = useNames();
  const one = group.length === 1 ? group[0] : undefined;
  const got = lanes.flatMap((lane) => {
    const run = lane.runs.find((r) => r.straight && r.landing?.id === one?.id);
    if (run) return [`live on ${lane.app.name} at ${clockAt(run.from)}`];
    return lane.failed.some((f) => f.landing?.id === one?.id) ? [`${lane.app.name} failed to deploy`] : [];
  });
  return (
    <div className="rr-peek pop" data-flip={at > 55 || undefined} style={{ left: at + "%" }}>
      {one ? (
        <>
          <strong>{one.title}</strong>
          <p>
            {names.landed(one)}
            {one.bot && " (bot)"}
            {one.pull && `, #${one.pull.number}`}, {landed(one, end, main)}
          </p>
          {got.length > 0 && <p className="first-letter:uppercase">{got.join(", ")}</p>}
        </>
      ) : (
        <>
          {group.slice(0, 5).map((l) => (
            <p key={l.id}>
              <b>{l.title}</b> {names.landed(l)}
            </p>
          ))}
          {group.length > 5 && <p>and {group.length - 5} more</p>}
        </>
      )}
      {group.some((l) => l.id === red?.id) && <p data-bad>{red!.checks.join(" and ") || "A check"} fails since it landed</p>}
    </div>
  );
}
