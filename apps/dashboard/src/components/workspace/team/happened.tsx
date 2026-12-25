import { Fragment, useEffect, useMemo, useRef, useState } from "react";
import { ChevronLeft, ChevronRight, Search } from "lucide-react";
import { Link } from "@/components/link";
import { Portrait } from "@/components/repo/avatar";
import { appsApi } from "@/lib/apps-api";
import { showNotice } from "@/lib/notice";
import type { Role, WorkspaceProject } from "@/lib/workspace-api";
import { manages } from "@/lib/workspace-members";
import { useWorkspace } from "@/lib/workspace-store";
import { askedOf } from "../../resource/address";
import { Face } from "../../resource/face";
import { bareDeploy } from "../../resource/service/data";
import { dayOf, stamp, whole } from "../../resource/service/words";
import { ProjectIcon } from "../project-icon";
import { asksSettings } from "../settings/open";
import { ofAlert, ofAudit, ofDeploys, ofEvents, type Did } from "./did";
import { eventsBefore, useMe, useNews } from "./news";
import { openTeam, useTeamOpen } from "./open";
import { appOf } from "./problem";
import { At, hrefOf, Line, More, Share, Shut, Unheard, useCards } from "./parts";
import { useProjectPeople } from "./people";
import { useOn, useRuns } from "./runs";
import { restOf, said } from "./said";
import { lookBack } from "./to-change";
import { useNames, whoOf } from "./who";

function Changed({ project, card, all, names, close }: { project: WorkspaceProject; card: string; all: Did[]; names: Map<string, string>; close?: () => void }) {
  const [more, setMore] = useState(false);
  const of = useCards(project)(card);
  const [first, ...rest] = all;
  const title = (
    <>
      {card ? <Face kind={of.kind} size={20} /> : <ProjectIcon project={project} className="size-5" />}
      <strong>{card ? of.name : project.name}</strong>
      <At ms={first.at} />
    </>
  );
  return (
    <li className="tw-changed">
      {card && of.here ? (
        <Link className="tw-of" href={hrefOf(project.id, first)} onClick={close}>
          {title}
        </Link>
      ) : (
        <div className="tw-of">{title}</div>
      )}
      <div>
        <Line d={first} names={names} />
        <More d={first} />
        <StillKnow project={project} d={first} />
        {more &&
          rest.map((d) => (
            <Fragment key={d.id}>
              <p>
                <Line d={d} names={names} />
                <At ms={d.at} />
              </p>
              <More d={d} />
            </Fragment>
          ))}
        {rest.length > 0 && (
          <button type="button" className="tw-link" aria-expanded={more} onClick={() => setMore(!more)}>
            {more ? "Less" : `${rest.length} more before it`}
          </button>
        )}
      </div>
    </li>
  );
}

type Gone = { user: string; handle?: string; role: Role; environments?: string[] | null };
/** Under a line that says somebody was taken out: what they may still know, for who can change it. Not once they're in again. */
function StillKnow({ project, d }: { project: WorkspaceProject; d: Did }) {
  if (!("event" in d) || d.event.kind !== "member.removed" || !manages(project.role)) return null;
  const { user, role } = d.event.data;
  // Going with the project to another organisation, they have no role to tell from.
  return typeof user === "string" && role ? <LookBack project={project} at={d.at} who={d.event.data as unknown as Gone} /> : null;
}
function LookBack({ project, at, who }: { project: WorkspaceProject; at: number; who: Gone }) {
  const { people } = useProjectPeople(project);
  const on = useOn(project);
  const [busy, setBusy] = useState(false);
  if (!people || people.some((p) => p.user === who.user)) return null;
  const look = async () => {
    setBusy(true);
    await lookBack(project, on, { user: who.user, handle: who.handle ?? "somebody", ways: [{ role: who.role, environments: who.environments ?? null }] }, at).catch(() =>
      showNotice({ text: "Couldn't read what they may still know.", error: true, action: { label: "Try again", run: () => void look() } }),
    );
    setBusy(false);
  };
  return (
    <button type="button" className="tw-link" aria-disabled={busy} onClick={() => !busy && void look()}>
      {busy ? "Looking…" : "What they may still know"}
    </button>
  );
}

/** What others changed since this person was here before, a row a card; behind it everything that happened. */
export default function HappenedPanel({ project, all: straight, wrongs, close, gone }: { project: WorkspaceProject; all?: boolean; /** Of everything, only what was wrong. */ wrongs?: boolean; close: () => void; /** After a card was chosen, where the list is in its way. */ gone?: () => void }) {
  const news = useNews(project);
  const runs = useRuns();
  const [all, setAll] = useState(!!straight || news.since === undefined);
  const did = useMemo(() => news.cards.flatMap(([, d]) => d), [news.cards]);
  const names = useNames(project, did);
  // Read once it's been open for them, and still marked while they read it.
  useEffect(() => () => void (straight || news.look()), []);
  if (all) return <Everything project={project} wrongs={!!wrongs} back={news.since === undefined ? undefined : () => setAll(false)} close={close} gone={gone} />;
  return (
    <>
      <h2 className="tw-head">
        Since {sinceSaid(news.since!)}
        <Shut close={close} />
      </h2>
      {news.cards.length ? (
        <ul>
          {news.cards.map(([card, d]) => (
            <Changed key={card} project={project} card={card} all={d} names={names} close={gone} />
          ))}
        </ul>
      ) : (
        !news.unheard.length && <p className="tw-say">{runs ? "Nobody changed the apps, the cards or the people." : "Nobody changed the cards or the people."}</p>
      )}
      <Unheard of={news.unheard} again={news.again} />
      <button type="button" className="tw-foot" onClick={() => setAll(true)}>
        Everything that happened <ChevronRight size={14} strokeWidth={1.5} />
      </button>
    </>
  );
}
/** "yesterday, 17:40". */
export const sinceSaid = (ms: number) => (dayOf(ms) === "Yesterday" ? `yesterday, ${stamp(ms).split(", ").at(-1)}` : stamp(ms));

/** One log read backwards: how far it's been read, and how to go on. */
type Log = { name: string; did: Did[]; oldest: number; older?: () => Promise<Log>; /** What was wrong, and nothing else. */ wrongs?: boolean };
const PAGE = 100;
const auditLog = async (project: string, had: Did[] = [], before?: number): Promise<Log> => {
  const page = await appsApi.projectActivity(project, { limit: PAGE, before });
  const did = [...had, ...page.map(ofAudit)];
  return { name: "the apps' settings", did, ...(page.length < PAGE ? { oldest: 0 } : { oldest: page.at(-1)!.at, older: () => auditLog(project, did, page.at(-1)!.seq) }) };
};
const eventLog = async (project: string, had: Did[] = [], before: number | null = null): Promise<Log> => {
  const page = await eventsBefore(project, before, PAGE);
  const did = [...had, ...ofEvents(page.events)];
  // Only what else happened fills this page: what's shown reaches back to where it's read whole.
  return { name: "the project's people and cards", did, ...(page.oldest <= 1 ? { oldest: 0 } : { oldest: page.events[0]?.at ?? had.at(-1)?.at ?? Date.now(), older: () => eventLog(project, did, page.oldest) }) };
};
/** What was wrong with the apps, what still is too. What's over is kept for 30 days. */
const wrongLog = async (project: string, had: Did[] = [], before?: number): Promise<Log> => {
  const page = await appsApi.alerts(project, { state: "all", limit: PAGE, before });
  const did = [...had, ...page.map(ofAlert)];
  return { name: "what was wrong", wrongs: true, did, ...(page.length < PAGE ? { oldest: 0 } : { oldest: page.at(-1)!.opened_at, older: () => wrongLog(project, did, page.at(-1)!.seq) }) };
};
const deployLog = async (service: string, name: string, previews: Set<string>, had: ReturnType<typeof bareDeploy>[] = [], before?: number): Promise<Log> => {
  const page = await appsApi.serviceDeploys(service, before);
  const all = [...had, ...page.map(bareDeploy)];
  const did = ofDeploys(all.filter((d) => !previews.has(d.environment)));
  return { name: `${name}'s deployments`, did, ...(page.length < PAGE ? { oldest: 0 } : { oldest: page.at(-1)!.created_at, older: () => deployLog(service, name, previews, all, page.at(-1)!.created_at) }) };
};

/** Every log of a project as one, never further back than all of them are read. `wrongs`: only what was wrong, as far back as that goes. */
function useEverything(project: string, runs: boolean | undefined, wrongs: boolean) {
  const [every, setLogs] = useState<Log[]>();
  const [unheard, setUnheard] = useState<string[]>([]);
  const [reading, setReading] = useState(false);
  const [tries, setTries] = useState(0);
  useEffect(() => {
    if (runs === undefined) return;
    let gone = false;
    const read = async () => {
      const services = runs ? await appsApi.services(project).catch(() => null) : [];
      const asked = [
        ...(runs ? [{ name: "the apps' settings", log: auditLog(project) }, { name: "what was wrong", log: wrongLog(project) }] : []),
        { name: "the project's people and cards", log: eventLog(project) },
        ...(services ?? []).map((s) => ({ name: `${s.name}'s deployments`, log: deployLog(s.id, s.name, new Set(s.environments.flatMap((e) => (e.ephemeral ? [e.name] : [])))) })),
      ];
      const heard = await Promise.allSettled(asked.map((a) => a.log));
      if (gone) return;
      setLogs(heard.flatMap((h) => (h.status === "fulfilled" ? [h.value] : [])));
      setUnheard([...(services ? [] : ["the apps' deployments"]), ...asked.filter((_, i) => heard[i].status === "rejected").map((a) => a.name)]);
    };
    void read();
    return () => void (gone = true);
  }, [project, runs, tries]);
  const logs = useMemo(() => (wrongs ? every?.filter((l) => l.wrongs) : every), [every, wrongs]);
  const from = Math.max(0, ...(logs ?? []).map((l) => l.oldest));
  const did = useMemo(() => logs?.flatMap((l) => l.did).filter((d) => d.at >= from).sort((a, b) => b.at - a.at), [logs, from]);
  const older = async () => {
    setReading(true);
    const next = await Promise.allSettled(every!.map((l) => (l.older && l.oldest === from && logs!.includes(l) ? l.older() : l)));
    setLogs(next.map((n, i) => (n.status === "fulfilled" ? n.value : every![i])));
    setUnheard(next.flatMap((n, i) => (n.status === "rejected" ? [every![i].name] : [])));
    setReading(false);
  };
  return { did, unheard, reading, older: from > 0 ? older : undefined, again: () => setTries((n) => n + 1) };
}

function Everything({ project, wrongs, back, close, gone }: { project: WorkspaceProject; wrongs: boolean; back?: () => void; close: () => void; gone?: () => void }) {
  const runs = useRuns();
  const from = useTeamOpen()?.from;
  const { did, unheard, reading, older, again } = useEverything(project.id, runs, wrongs);
  const names = useNames(project, did ?? none);
  const me = useMe();
  const card = useCards(project);
  const { inventory } = useWorkspace();
  const [words, setWords] = useState("");
  const [who, setWho] = useState<string>();
  const field = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (matchMedia("(pointer: coarse)").matches) return;
    // The address follows two frames after what was over the column is closed. Under a page or the settings nobody types here.
    let left = 3;
    let next = requestAnimationFrame(function wait() {
      if (--left) return void (next = requestAnimationFrame(wait));
      if (gone || !(asksSettings(location.search) || askedOf(location.search).card)) field.current?.focus();
    });
    return () => cancelAnimationFrame(next);
  }, []);
  const rows = useMemo(() => (did ?? []).map((d) => ({ d, who: whoOf(d.who, names), text: `${said(d, names, inventory).line} ${restOf(d).rest.map((r) => r.name).join(" ")} ${whoOf(d.who, names).name} ${d.card ? card(d.card).name : ""} ${d.env ?? ""} ${"alert" in d ? d.alert.about : ""}`.toLowerCase() })), [did, names, inventory]);
  const people = [...new Set(rows.filter((r) => r.who.kind === "person").map((r) => r.who.name))].slice(0, 5);
  const found = rows.filter((r) => (!who || r.who.name === who) && r.text.includes(words.trim().toLowerCase()));
  const days = Map.groupBy(found, (r) => dayOf(r.d.at));
  return (
    <>
      <h2 className="tw-head">
        {back && (
          <button type="button" aria-label="Back" onClick={back}>
            <ChevronLeft size={16} strokeWidth={1.5} />
          </button>
        )}
        Everything that happened
        <Share project={project.id} open={{ what: "happened", all: true, wrongs }} />
        <Shut close={close} />
      </h2>
      <div className="tw-filter">
            <Search size={14} strokeWidth={1.5} />
            <input ref={field} value={words} onChange={(e) => setWords(e.target.value)} placeholder="Find a card, a setting, a person" aria-label="Find in everything that happened" autoComplete="off" spellCheck={false} />
            <span>
            {runs && (
              <button type="button" className="tw-wrongs" aria-pressed={wrongs} onClick={() => openTeam({ what: "happened", all: true, wrongs: !wrongs }, from)}>
                Problems
              </button>
            )}
            {people.length > 1 &&
              people.map((name) => (
                <button key={name} type="button" aria-pressed={who === name} aria-label={`Only ${name}`} title={name === names.get(me ?? "") ? `${name} (you)` : name} onClick={() => setWho(who === name ? undefined : name)}>
                  <Portrait name={name} size={20} />
                </button>
              ))}
            </span>
      </div>
      {!did ? (
        <div className="tw-wait" aria-busy="true" aria-label="Loading">
          <i />
          <i />
          <i />
        </div>
      ) : (
          <div className="tw-log" data-empty={!rows.length || undefined}>
            {[...days].map(([day, all]) => (
              <section key={day} aria-label={day}>
                <h3>{day}</h3>
                {all.map(({ d }) => {
                  const of = d.card ? card(d.card) : undefined;
                  const inside = (
                    <>
                      <Line d={d} names={names} card={"alert" in d && !of?.here ? appOf(d.alert) : of?.name} />
                      <time dateTime={new Date(d.at).toISOString()} title={whole(d.at)}>
                        {stamp(d.at).split(", ").at(-1)}
                      </time>
                    </>
                  );
                  return (
                    <Fragment key={`${d.card} ${d.env} ${d.id}`}>
                      {of?.here ? (
                        <Link href={hrefOf(project.id, d)} onClick={/* It opens in the list's place. */ "alert" in d ? undefined : gone}>
                          {inside}
                        </Link>
                      ) : (
                        <div>{inside}</div>
                      )}
                      <More d={d} find={words} />
                      <StillKnow project={project} d={d} />
                    </Fragment>
                  );
                })}
              </section>
            ))}
            {!found.length && !unheard.length && <p className="tw-say">{rows.length ? "Nothing like that" : wrongs ? "Nothing was wrong in the last 30 days." : "Nothing happened yet."}{rows.length > 0 && older ? " this far back." : rows.length > 0 ? "." : ""}</p>}
            {older && (
              <button type="button" className="tw-foot" onClick={() => void older()} disabled={reading}>
                {reading ? "Reading…" : "Older"}
              </button>
            )}
          </div>
      )}
      {did && !(wrongs && !rows.length) && <p className="tw-unseen">{wrongs ? "What's over is kept for 30 days." : "Changes inside databases, queues and buckets aren't in this list."}</p>}
      <Unheard of={unheard} again={again} />
    </>
  );
}
const none: Did[] = [];
