import { Fragment, useEffect, useMemo, useRef, useState } from "react";
import { ArrowUp, BellPlus, Braces, Check, ChevronDown, Download, Ellipsis, Forward, Pause, Play, Search, Telescope, X } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuTrigger } from "@/components/agents/ui/menu";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";
import { drainsFor, logsTarget } from "@/components/apps/search-logs";
import { settingsHref } from "@/components/workspace/settings/open";
import { appsApi, type LogDrain } from "@/lib/apps-api";
import { useKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { callQuiet } from "@/lib/roll-api";
import { appLogsHref } from "@/lib/search-discover";
import { useWorkspace } from "@/lib/workspace-store";
import { usePageAddress } from "../address";
import { Choice } from "../settings";
import { Button, Failed, Lost, Say, Wait } from "../states";
import { calledBy, type Deploy } from "./data";
import type { Desk } from "./desk";
import { Errors } from "./errors";
import { useLines, type Ask } from "./log-data";
import { asJson, asText, entriesOf, finds, isBad, looksLikeAKey, narrowOf, only, spread, stoppedCopies, whyStopped, withEnds, type Entry, type Kind } from "./log-model";
import { Rows } from "./log-rows";
import { brokenOf, crashesOf, titleOf, wayBack, type Crash } from "./model";
import { GoBack } from "./go-back";
import { Environments } from "./parts";
import { save } from "./save-file";
import { ago, envName, sha, stamp } from "./words";

const kinds: readonly (readonly [Kind, string])[] = [
  ["output", "Output"],
  ["requests", "Requests"],
  ["build", "Build"],
  ["errors", "Errors"],
];

export function Logs({ desk }: { desk: Desk }) {
  const { app, asked, go } = desk;
  const web = app.service.value?.run.type === "web";
  const kind = kinds.find(([k]) => k === asked.show)?.[0] ?? "output";
  const deploys = app.deploys.value;
  const every = asked.item === "all";
  const named = deploys?.find((d) => d.id === asked.item);
  // Nobody chose one: what's live prints, and the newest is what's being built. A request roll answered itself has none.
  const usual = kind === "build" ? deploys?.[0] : kind === "output" ? (deploys?.find((d) => d.id === app.env.value?.active?.id) ?? deploys?.[0]) : undefined;
  const of = every && kind !== "build" ? undefined : (named ?? usual);
  const show = (k: Kind) => go({ show: k === "output" ? null : k, only: null, end: null, instance: null, find: null, ...(every || (k === "build") !== (kind === "build") ? {} : { item: asked.item }) });
  return (
    <div className="ap-page ap-logs">
      <div className="ap-bar">
        <Environments desk={desk} />
        {kind !== "errors" && deploys && <PickDeploy desk={desk} of={of} every={kind !== "build"} />}
        <div className="ap-end">
          <Choice label="What to read" value={kind} options={kinds.filter(([k]) => web || k !== "requests")} onChange={show} />
        </div>
      </div>
      {asked.item && !every && deploys && !named && <Lost clear={() => go({ item: null }, true)}>That deployment isn't here any more. This is the one that's live.</Lost>}
      <CopyStopped desk={desk} kind={kind} />
      {kind === "errors" ? (
        <Errors desk={desk} />
      ) : app.env.value && deploys ? (
        deploys.length ? (
          <Lines key={kind + app.name} desk={desk} kind={kind} of={of} />
        ) : (
          <Say title="Nothing has run here yet">What it prints shows here from its first deploy on.</Say>
        )
      ) : app.env.error || app.deploys.error ? (
        <Failed what="its logs" error={(app.env.error ?? app.deploys.error)!} again={app.env.again} />
      ) : (
        <Wait />
      )}
    </div>
  );
}

/** Where the project's lines are copied to. */
const useCopies = ({ project }: Desk) => {
  const path = `/v1/apps/projects/${encodeURIComponent(project.id)}/drains`;
  return useKnown<LogDrain[]>(path, { read: () => callQuiet<LogDrain[]>(path) });
};
/** Whoever counts on a copy hears here that it stopped, and why. */
function CopyStopped({ desk, kind }: { desk: Desk; kind: Kind }) {
  const { inventory } = useWorkspace();
  const { leave } = usePageAddress();
  const copies = stoppedCopies(useCopies(desk).value ?? [], kind, desk.app.id, desk.app.name);
  if (!copies.length) return null;
  return (
    <p className="rp-note ap-stopped" role="status">
      <span>{whyStopped(copies, (ref) => inventory.get(`search:${ref}`)?.name)}</span>
      {desk.rights.manage && <Button onClick={() => leave(settingsHref(desk.project.id, "logs"))}>Send them somewhere else</Button>}
    </p>
  );
}

/** Whose lines these are, always over them. */
function PickDeploy({ desk, of, every }: { desk: Desk; of?: Deploy; every: boolean }) {
  const { app, who, go } = desk;
  const all = app.deploys.value ?? [];
  const live = app.env.value?.active?.id;
  const title = (d: Deploy) => titleOf(d, all).title;
  const tone = (d: Deploy) => (d.status === "failed" || (d.id === live && app.env.value?.state === "crashed") ? "failed" : d.id === live ? "online" : "idle");
  if (!all.length) return null;
  const pick = (item: string | null) => go({ item, end: null, instance: null });
  return (
    <Menu>
      <MenuTrigger className="ap-pick" aria-label="Deployment">
        {of ? (
          <>
            <i className="ap-dot" data-tone={tone(of)} />
            <span>{title(of)}</span>
            {sha(of.revision) && <code>{sha(of.revision)}</code>}
          </>
        ) : (
          <span>Every deployment</span>
        )}
        <ChevronDown />
      </MenuTrigger>
      <MenuPopup align="start" className="ap-deploy-menu">
        {every && (
          <MenuItem onClick={() => pick("all")}>
            Every deployment
            {!of && <Check className="ml-auto" />}
          </MenuItem>
        )}
        {all.slice(0, 30).map((d) => (
          <MenuItem key={d.id} onClick={() => pick(d.id)}>
            <i className="ap-dot" data-tone={tone(d)} />
            <span className="ap-menu-line">
              <span>{title(d)}</span>
              <small>
                {[calledBy(who(d.person ?? d.actor)), d.id === live ? "live" : ago(d.created_at)].filter(Boolean).join(", ").replace(/^you/, "You")}
              </small>
            </span>
            {d.id === of?.id && <Check className="ml-auto" />}
          </MenuItem>
        ))}
      </MenuPopup>
    </Menu>
  );
}

const day = 86_400_000;
function Lines({ desk, kind, of }: { desk: Desk; kind: Exclude<Kind, "errors">; of?: Deploy }) {
  const { app, asked, go, rights } = desk;
  const env = app.env.value!;
  const end = Number(asked.end) || undefined;
  const [typed, type] = useState(asked.find ?? "");
  const [find, look] = useState(asked.find ?? "");
  // Going back from the lines around one brings what was looked for again, and forward takes it out. What was never in the address stays.
  const had = useRef(asked.find);
  useEffect(() => {
    const was = had.current;
    had.current = asked.find;
    if (!asked.find && (!was || was !== find)) return;
    type(asked.find ?? "");
    look(asked.find ?? "");
  }, [asked.find]);
  const field = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLDivElement>(null);

  const crashes = useMemo(() => crashesOf(app.events.value ?? [], app.name), [app.events.value, app.name]);
  const crash = end ? crashes.find((c) => c.at === end && (!asked.instance || c.instance === asked.instance)) : undefined;
  const words = only[kind as keyof typeof only] as Record<string, { name: string; apart?: boolean }> | undefined;
  const narrow = narrowOf(kind, asked.only);
  const ask: Ask = { id: app.id, env: app.name, kind, deploy: of?.id, instance: asked.instance, narrow, find: find || undefined, end: end && end + (crash ? 1500 : 0) };
  const { lines, live, lost, error, older, asking, stopped, earlier, again } = useLines(ask);

  const entries = useMemo(() => {
    const read = entriesOf(lines ?? []);
    // How it ended is in neither of the two it prints to.
    if (kind !== "output" || asked.only === "stdout" || asked.only === "stderr") return read;
    const from = older ? (read.at(-1)?.line.t ?? 0) : 0;
    const match = finds(find);
    const ends = crashes.filter((c) => (!of || c.deployment === of.id) && (!asked.instance || c.instance === asked.instance) && (!end || c.at <= end) && (find ? true : c.at >= from));
    return withEnds(read, ends).filter((e) => !e.ended || match(e));
  }, [lines, kind, asked.only, asked.instance, older, crashes, of, end, find]);
  const matching = useMemo(() => entries.filter(finds(typed)), [entries, typed]);

  // Held where somebody reads: lines that come meanwhile wait, and are counted.
  const [paused, pause] = useState<number | null>(null);
  const [away, setAway] = useState<number | null>(null);
  const hold = paused ?? away;
  const shown = useMemo(() => (hold === null ? matching : matching.filter((e) => e.line.t <= hold)), [matching, hold]);
  const waiting = matching.length - shown.length;
  const newest = () => matching[0]?.line.t ?? Date.now();
  const top = () => {
    pause(null);
    setAway(null);
    list.current?.scrollTo({ top: 0 });
  };

  const instances = useMemo(() => {
    const known = [...env.instances.filter((i) => !of || i.deployment === of.id).map((i) => i.id), ...crashes.filter((c) => !of || c.deployment === of.id).map((c) => c.instance)];
    return [...new Set(known.filter((i): i is string => !!i))];
  }, [env.instances, crashes, of]);
  const kept = `${env.log_retention_days ?? 7} days`;
  const search = () => {
    const words = typed.trim();
    look(words);
    // In the address, so that its link finds the same for a colleague.
    const said = words && !looksLikeAKey(words) ? words : null;
    if (said !== (asked.find ?? null)) go({ find: said }, true);
  };
  const clear = () => {
    type("");
    look("");
    if (asked.find) go({ find: null }, true);
  };
  /** In one go: the second of two would put the words back in the address. */
  const everything = () => {
    type("");
    look("");
    go({ find: null, only: null, instance: null }, true);
  };
  const reading = !!lines;
  const jump = (to: number | null) => {
    top();
    go({ end: to ? String(to) : null, instance: null });
  };
  /** All that was printed until half a minute after a line that was found. */
  const around = (at: number) => {
    top();
    type("");
    look("");
    go({ find: null, only: null, end: String(at + 30_000) });
  };

  return (
    <>
      <div className="ap-tools">
        <form
          role="search"
          onSubmit={(e) => {
            e.preventDefault();
            if (kind !== "build") search();
          }}
        >
          <Search />
          <input
            ref={field}
            value={typed}
            onChange={(e) => {
              type(e.target.value);
              if (!e.target.value) clear();
            }}
            onKeyDown={(e) => {
              if (e.key !== "Escape" || !typed) return;
              e.preventDefault();
              e.stopPropagation();
              clear();
            }}
            placeholder={kind === "requests" ? "Find a path, a status or an address" : "Find in the lines"}
            aria-label="Find in the lines"
            autoComplete="off"
            spellCheck={false}
            enterKeyHint="search"
          />
          {typed && (
            <button type="button" aria-label="Clear" onClick={clear}>
              <X />
            </button>
          )}
        </form>
        {words && (
          <Menu>
            <MenuTrigger className="ap-pick" data-on={asked.only || undefined} aria-label="Which lines">
              {words[asked.only ?? ""]?.name ?? "Everything"}
              <ChevronDown />
            </MenuTrigger>
            <MenuPopup align="end">
              {Object.entries({ "": { name: "Everything", apart: false }, ...words }).map(([id, w]) => (
                <Fragment key={id}>
                  {w.apart && <MenuSeparator />}
                  <MenuItem onClick={() => go({ only: id || null }, true)}>
                    {w.name}
                    {(asked.only ?? "") === id && <Check className="ml-auto" />}
                  </MenuItem>
                </Fragment>
              ))}
            </MenuPopup>
          </Menu>
        )}
        {kind !== "build" && (instances.length > 1 || asked.instance) && (
          <Menu>
            <MenuTrigger className="ap-pick" data-on={asked.instance || undefined} aria-label="Instance">
              {asked.instance ? <code>{asked.instance}</code> : `All ${instances.length} instances`}
              <ChevronDown />
            </MenuTrigger>
            <MenuPopup align="end">
              <MenuItem onClick={() => go({ instance: null }, true)}>
                Every instance
                {!asked.instance && <Check className="ml-auto" />}
              </MenuItem>
              {instances.map((i) => (
                <MenuItem key={i} onClick={() => go({ instance: i }, true)}>
                  <code>{i}</code>
                  {i === asked.instance && <Check className="ml-auto" />}
                </MenuItem>
              ))}
            </MenuPopup>
          </Menu>
        )}
        {kind !== "build" && <When end={end} jump={jump} />}
        <Rest desk={desk} entries={matching} find={find || typed.trim()} kind={kind} of={of} />
      </div>

      {crash && <HowItEnded desk={desk} crash={crash} crashes={crashes.filter((c) => !of || c.deployment === of.id)} jump={jump} />}
      {end && !crash && (
        <p className="ap-said">
          Up to {stamp(end)}.<button type="button" onClick={() => jump(null)}>Back to now</button>
        </p>
      )}
      {find && reading && (
        <div className="ap-found">
          <p className="ap-said">
            {older ? `The newest ${matching.length}` : matching.length} {matching.length === 1 ? "line" : "lines"} in the last {kept} with “{find}”.
            <button type="button" onClick={clear}>Back to now</button>
          </p>
          {looksLikeAKey(find) && <p className="ap-said">It looks like a password or a key, so it isn't in this page's address.</p>}
          {matching.length > 1 && <Spread entries={matching} from={older ? matching.at(-1)!.line.t : Date.now() - (env.log_retention_days ?? 7) * day} />}
        </div>
      )}

      <div
        className="ap-list"
        ref={list}
        role="log"
        aria-live="off"
        aria-label={`${kinds.find(([k]) => k === kind)![1]} of ${of ? titleOf(of, app.deploys.value ?? []).title : "every deployment"} in ${envName(app.name)}`}
        tabIndex={0}
        onScroll={(e) => {
          const down = e.currentTarget.scrollTop > 60;
          if (down !== (away !== null)) setAway(down ? newest() : null);
        }}
      >
        {error && !lines ? (
          <Failed what="its logs" error={error} />
        ) : !reading ? (
          <Wait />
        ) : (
          <>
            {!find && !end && kind !== "build" && (
              <div className="ap-live">
                {stopped ? (
                  <span role="status">
                    {stopped}{" "}
                    <button type="button" onClick={again}>
                      Try again
                    </button>
                  </span>
                ) : lost ? (
                  <span>Lost the connection. Trying again…</span>
                ) : (
                  <button type="button"
                    onClick={() => {
                      if (paused === null) pause(newest());
                      else top();
                    }}
                  >
                    {paused === null ? <Pause /> : <Play />}
                    {paused === null ? (live ? "Live" : "Connecting…") : "Paused"}
                  </button>
                )}
              </div>
            )}
            {shown.length ? (
              <Rows desk={desk} entries={shown} several={!of} crash={crash} many={!asked.instance && instances.length > 1} older={older} asking={asking} earlier={earlier} around={find ? around : undefined} />
            ) : (
              <Empty desk={desk} kind={kind} of={of} typed={typed} find={find} kept={kept} narrowed={!!asked.only || !!asked.instance} level={!!narrow.level} search={search} clear={everything} />
            )}
          </>
        )}
      </div>
      {waiting > 0 && (
        <button type="button" className="ap-new" onClick={top}>
          <ArrowUp />
          {waiting === 1 ? "1 new line" : `${waiting} new lines`}
        </button>
      )}
      {!!rights && typed && !find && kind !== "build" && shown.length > 0 && (
        <p className="ap-foot">
          In the lines that are here.<button type="button" onClick={search}>Look through all {kept}</button>
        </p>
      )}
    </>
  );
}

/** Why a process ended, over the last things it said. */
function HowItEnded({ desk, crash, crashes, jump }: { desk: Desk; crash: Crash; crashes: Crash[]; jump: (to: number | null) => void }) {
  const { app, go, rights } = desk;
  const all = app.deploys.value ?? [];
  const live = app.env.value?.active?.id;
  const i = crashes.indexOf(crash);
  const back = crash.deployment === live && rights.deploy ? wayBack(all, live, brokenOf(app.events.value ?? [], app.name)) : undefined;
  const to = (c: Crash) => go({ end: String(c.at), instance: c.instance }, true);
  return (
    <section className="ap-needs ap-ended">
      <article data-bad>
        <i />
        <div>
          <strong>{crash.reason}</strong>
          <p className="ap-line">
            <time dateTime={new Date(crash.at).toISOString()}>{stamp(crash.at)}</time>
            {crash.instance && <code>{crash.instance}</code>}
            {crashes.length > 1 && <span>{i === 0 ? `The last of ${crashes.length}` : `${crashes.length - i} of ${crashes.length}`}</span>}
          </p>
        </div>
        {crashes.length > 1 && (
          <>
            <Button disabled={i === crashes.length - 1} onClick={() => to(crashes[i + 1])}>
              The one before
            </Button>
            <Button disabled={i === 0} onClick={() => to(crashes[i - 1])}>
              The next
            </Button>
          </>
        )}
        <Button onClick={() => jump(null)}>Back to now</Button>
        {back && <GoBack desk={desk} to={back} main />}
      </article>
    </section>
  );
}

/** The lines up to some time, instead of now. */
function When({ end, jump }: { end?: number; jump: (to: number | null) => void }) {
  const [open, setOpen] = useState(false);
  const go = (to: number | null) => {
    setOpen(false);
    jump(to);
  };
  const local = (ms: number) => new Date(ms - new Date(ms).getTimezoneOffset() * 60_000).toISOString().slice(0, 16);
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger className="ap-pick" data-on={end || undefined} aria-label="Up to when">
        {end ? stamp(end) : "Now"}
        <ChevronDown />
      </PopoverTrigger>
      <PopoverPopup align="end" sideOffset={6} className="ap-when">
        {(
          [
            ["Now", null],
            ["15 minutes ago", 15 * 60_000],
            ["An hour ago", 3_600_000],
            ["Yesterday at this time", day],
          ] as const
        ).map(([name, back]) => (
          <button type="button" key={name} onClick={() => go(back && Date.now() - back)}>
            {name}
          </button>
        ))}
        <form
          onSubmit={(e) => {
            e.preventDefault();
            const at = new Date(new FormData(e.currentTarget).get("at") as string).getTime();
            if (at) go(at);
          }}
        >
          <input type="datetime-local" name="at" aria-label="Up to" defaultValue={local(end ?? Date.now())} max={local(Date.now())} />
          <Button type="submit">Go</Button>
        </form>
      </PopoverPopup>
    </Popover>
  );
}

/** What's done with the lines, and not to them. */
function Rest({ desk, entries, find, kind, of }: { desk: Desk; entries: readonly Entry[]; find: string; kind: Kind; of?: Deploy }) {
  const { app, project, rights } = desk;
  const { leave } = usePageAddress();
  const drains = useCopies(desk);
  const file = `${desk.card.name}-${app.name}-${kind}`;
  const clusters = project.resources.filter((r) => r.kind === "search").map((r) => r.ref);
  const target = kind === "output" && drains.value && clusters.length ? logsTarget(drainsFor(drains.value, app.id, app.name), clusters) : null;
  const tell = async () => {
    try {
      const s = await appsApi.service(app.id);
      const was = s.run.alerts;
      await appsApi.update(app.id, { run: { alerts: { memory_pct: 90, error_pct: 5, p95_ms: 0, ...was, log_match: find } } });
      showNotice({ text: `You hear about it when ${was?.log_count ?? 10} lines in 5 minutes say “${find}”.`, action: { label: "Undo", run: () => void appsApi.update(app.id, { run: { alerts: was } }).catch((e) => noticeFailed("Couldn't undo it", e)) } });
    } catch (e) {
      noticeFailed("Couldn't set it", e);
    }
  };
  return (
    <Menu>
      <MenuTrigger className="ap-pick" aria-label="More">
        <Ellipsis />
      </MenuTrigger>
      <MenuPopup align="end">
        <MenuItem disabled={!entries.length} onClick={() => save(file + ".log", asText(entries))}>
          <Download />
          Download as text
        </MenuItem>
        <MenuItem disabled={!entries.length} onClick={() => save(file + ".ndjson", asJson(entries), "application/x-ndjson")}>
          <Braces />
          Download as JSON lines
        </MenuItem>
        {kind === "output" && rights.service && (
          <MenuItem disabled={!find || looksLikeAKey(find)} onClick={() => void tell()}>
            <BellPlus />
            {find ? `Tell us when it says “${find.length > 24 ? find.slice(0, 24) + "…" : find}”` : "Tell us when it says what you look for"}
          </MenuItem>
        )}
        {target?.cluster && (
          <MenuItem onClick={() => leave(appLogsHref({ cluster: target.cluster!, stream: target.stream, service: app.id, environment: app.name, deployment: of?.id }))}>
            <Telescope />
            Open in search
          </MenuItem>
        )}
        {rights.manage && kind !== "build" && (
          <MenuItem onClick={() => leave(settingsHref(project.id, "logs"))}>
            <Forward />
            Send a copy somewhere
          </MenuItem>
        )}
        <MenuSeparator />
        <p className="ap-note">Everyone in the project can read these. Don't log people's data.</p>
      </MenuPopup>
    </Menu>
  );
}

function Empty({ desk, kind, of, typed, find, kept, narrowed, level, search, clear }: { desk: Desk; kind: Kind; of?: Deploy; typed: string; find: string; kept: string; narrowed: boolean; /** By how bad they say they are. */ level: boolean; search: () => void; clear: () => void }) {
  const env = desk.app.env.value!;
  if (find) return <Say title={`Nothing says “${find}”`} action={<Button onClick={clear}>Show everything</Button>}>In the last {kept}, which is how long lines are kept.</Say>;
  if (typed && kind !== "build") return <Say title="None of the lines here match" action={<Button data-main="" onClick={search}>Look through all {kept}</Button>} />;
  if (typed || narrowed) return <Say title="None of the lines match" action={<Button onClick={clear}>Show everything</Button>}>{level && "Only lines that say it themselves count, as in level=info."}</Say>;
  if (kind === "build") return of && (of.trigger === "rollback" || of.trigger === "settings" || of.trigger === "promote") ? <Say title="Nothing was built">It started a version that was built before.</Say> : <Say title="No lines yet">They show here as it's built.</Say>;
  if (kind === "requests") return <Say title="No requests yet">{desk.host ? `The first one to ${desk.host} shows here.` : "The first one shows here."}</Say>;
  if (env.state === "stopped" || env.state === "suspended") return <Say title="It's asleep">It prints again when it's woken.</Say>;
  return <Say title="It hasn't printed anything">What it writes to its output shows here, a moment later.</Say>;
}

function Spread({ entries, from }: { entries: readonly Entry[]; from: number }) {
  const now = Date.now();
  const bars = spread(entries, from, now);
  const at = (i: number) => stamp(from + ((now - from) * i) / bars.length);
  const most = Math.max(...bars.map((b) => b.all));
  const bad = entries.filter(isBad).length;
  return (
    <div className="ap-spread" role="img" aria-label={`When they were, from ${stamp(from)} to now${bad ? `. ${bad} went wrong` : ""}`}>
      {bars.map((b, i) => (
        <i
          key={i}
          style={{ height: b.all ? `${Math.max(8, (b.all / most) * 100)}%` : 1 }}
          data-bad={b.bad ? "" : undefined}
          title={b.all ? `${b.all} ${b.all === 1 ? "line" : "lines"}${b.bad ? `, ${b.bad} went wrong` : ""}. ${at(i)} to ${at(i + 1)}` : undefined}
        />
      ))}
    </div>
  );
}
