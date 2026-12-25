import { useEffect, useRef, useState, type ReactNode } from "react";
import { appsApi, type Incident, type IncidentState } from "@/lib/apps-api";
import { saving, setKnown, useKnown } from "@/lib/known";
import { toDo } from "@/lib/reauth";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { AddButton, Pick, Setting } from "../../resource/settings";
import { Ask, Field, InPlace, Unread } from "../../resource/service/settings-parts";
import { clockAt } from "../../resource/trace";
import { dayAt, stamp } from "../../resource/service/words";
import { Place, type Of } from "./parts";

/** As the page itself says them. */
const words: Record<IncidentState, string> = { investigating: "Investigating", identified: "Identified", monitoring: "Monitoring", resolved: "Resolved", scheduled: "Planned", maintenance: "Maintenance" };
const ways: readonly IncidentState[] = ["investigating", "identified", "monitoring", "resolved"];
/** What most say next. */
const next: Partial<Record<IncidentState, IncidentState>> = { investigating: "identified", identified: "monitoring" };
const DAY = 86_400_000;
const isOver = (i: Incident) => i.resolved_at !== null;
/** "tomorrow, 22:00", within a sentence. */
const on = (ms: number) => dayAt(ms).replace(/^(To|Yester)/, (d) => d.toLowerCase());
const during = ({ from, until }: { from: number; until: number }) => `${dayAt(from)} to ${new Date(from).toDateString() === new Date(until).toDateString() ? clockAt(until / 1000) : on(until)}`;
/** What it's about in a line: how it stands, and since or until when. */
const saysOf = (i: Incident) =>
  i.state === "scheduled" && i.scheduled ? `Planned for ${on(i.scheduled.from)}` : i.state === "maintenance" && i.scheduled ? `Until ${on(i.scheduled.until)}` : isOver(i) ? `Over, ${stamp(i.resolved_at!)}` : `${words[i.state]}, since ${stamp(i.started_at)}`;

/** As a `datetime-local` field has it, in the time of whoever looks. */
const local = (ms: number) => new Date(ms - new Date(ms).getTimezoneOffset() * 60_000).toISOString().slice(0, 16);
/** Tomorrow evening, which can be changed. */
function evening(): number {
  const at = new Date();
  at.setDate(at.getDate() + 1);
  return at.setHours(22, 0, 0, 0);
}
/** What the server refuses, said before it's asked (`maintenance_window` in crates/apps-control/src/status_page.rs). */
export function wrongTime(from: number, until: number, now = Date.now()): string | undefined {
  if (!(from > now)) return "It begins in the past";
  if (from > now + 90 * DAY) return "It can begin at most 90 days from now";
  if (!(until > from)) return "It ends before it begins";
  if (until > from + 7 * DAY) return "It can take a week at most";
}

const Says = ({ label, value, example }: { label: string; value?: string; example?: string }) => (
  <Ask what={label}>
    <textarea name="text" className="ps-says" rows={3} maxLength={2000} required defaultValue={value} placeholder={example} aria-label={label} autoFocus={value !== undefined} />
  </Ask>
);

type IncidentsProps = { project: WorkspaceProject; kept: Of["kept"]; path: string; /** May post on the page. */ writes: boolean };
/** What the page tells of: problems its checks found or somebody wrote, and work that's planned. */
export function Incidents({ project, kept, path: page, writes }: IncidentsProps) {
  const path = `${page}/incidents`;
  const heard = useKnown<Incident[]>(path, { read: () => appsApi.incidents(project.id), every: 30_000 });
  const [open, setOpen] = useState<string>();
  const [adds, add] = useState<"problem" | "work">();
  const [closed, close] = useState<"problem" | "work">();
  const [more, showMore] = useState(false);
  const all = heard.value;
  if (!all) return heard.error ? <Unread name="Incidents" again={() => void heard.again()} /> : <Setting name="Incidents" />;
  const over = all.filter(isOver);
  const shown = [...all.filter((i) => !isOver(i)), ...(more ? over : over.slice(0, 3))];
  const post = async (what: string, body: Parameters<typeof appsApi.postIncident>[1], say: string) => {
    const { id } = await saving(path, () => toDo(what, () => appsApi.postIncident(project.id, body)));
    await heard.again();
    setOpen(id);
    kept.keep(say);
  };
  const done = () => {
    close(adds);
    add(undefined);
  };
  const zone = Intl.DateTimeFormat().resolvedOptions().timeZone.replace(/_/g, " ");
  return (
    <Setting name="Incidents" hint="One opens by itself when a check fails or a heartbeat doesn't come, and closes once it's back.">
      {shown.length > 0 && (
        <div className="ps-places">
          {shown.map((i) => (
            <Place key={i.id} name={i.title} says={saysOf(i)} open={open === i.id} toggle={() => setOpen(open === i.id ? undefined : i.id)}>
              <Told
                i={i}
                writes={writes}
                say={async (state, text) => {
                  await saving(path, () => toDo("Post it on the status page", () => appsApi.updateIncident(project.id, i.id, { state, text })));
                  const at = Date.now();
                  setKnown<Incident[]>(path, (was) => was.map((x) => (x.id === i.id ? { ...x, state, resolved_at: state === "resolved" ? at : x.resolved_at, updates: [...x.updates, { at, state, text }] } : x)));
                  void heard.again();
                  kept.keep(state === "resolved" ? "It's over, and the page says so" : "It's on the page");
                }}
              />
            </Place>
          ))}
        </div>
      )}
      {over.length > 3 && !more && (
        <button type="button" className="ls-button ps-more" data-quiet onClick={() => showMore(true)}>
          Show all {all.length}
        </button>
      )}
      {writes && adds === "problem" && (
        <InPlace
          verb="Post it"
          under="Anybody can read it. It can't be taken back, only answered with news."
          close={done}
          save={async (said) => {
            if (!said("title") || !said("text")) return "It needs both";
            await post("Post it on the status page", { title: said("title"), text: said("text") }, "It's on the page");
          }}
        >
          <Ask what="What's wrong">
            <Field name="title" says="Checkout is slow" aria-label="What's wrong" maxLength={120} required autoFocus spellCheck />
          </Ask>
          <Says label="What to say" example="Orders take up to a minute. We're looking into it." />
        </InPlace>
      )}
      {writes && adds === "work" && (
        <InPlace
          verb="Post it"
          under={`In ${zone}. It begins and ends by itself, and meanwhile nobody is told when something on the page doesn't answer.`}
          close={done}
          save={async (said) => {
            if (!said("title") || !said("text")) return "It needs a title and what to say";
            const [starts_at, ends_at] = [new Date(said("from")).getTime(), new Date(said("until")).getTime()];
            const wrong = wrongTime(starts_at, ends_at);
            if (wrong) return wrong;
            await post("Post it on the status page", { title: said("title"), text: said("text"), state: "scheduled", starts_at, ends_at }, "It's planned, and the page says so");
          }}
        >
          <Ask what="What happens">
            <Field name="title" says="A bigger database" aria-label="What happens" maxLength={120} required autoFocus spellCheck />
          </Ask>
          <Says label="What to say" example="The shop is read-only for about ten minutes." />
          <Ask what="When">
            <span className="ps-when">
              <Field name="from" says="It begins" type="datetime-local" defaultValue={local(evening())} required />
              to
              <Field name="until" says="It ends" type="datetime-local" defaultValue={local(evening() + 3_600_000)} required />
            </span>
          </Ask>
        </InPlace>
      )}
      {writes && !adds && (
        <div className="ps-adds">
          <AddButton autoFocus={closed === "problem"} onClick={() => add("problem")}>
            Report a problem
          </AddButton>
          <AddButton autoFocus={closed === "work"} onClick={() => add("work")}>
            Plan maintenance
          </AddButton>
        </div>
      )}
    </Setting>
  );
}

type News = { state: IncidentState; text: string; /** Its button says it all, so there's nothing to pick. */ only?: true; under?: ReactNode };
function Told({ i, writes, say }: { i: Incident; writes: boolean; say: (state: IncidentState, text: string) => Promise<void> }) {
  const [news, set] = useState<News>();
  const planned = i.state === "scheduled";
  const works = planned || i.state === "maintenance";
  const here = useRef<HTMLDivElement>(null);
  // What was pressed is gone: its place in the list has the focus then, or the button that opened the form.
  const was = useRef(news);
  useEffect(() => {
    if (was.current && !news && !here.current!.contains(document.activeElement)) (here.current!.querySelector<HTMLElement>(".ps-does > button") ?? here.current!.closest(".ls-folded")?.querySelector("button"))?.focus({ preventScroll: true });
    was.current = news;
  }, [news]);
  return (
    <div ref={here}>
      {i.scheduled && <p className="ps-during">{during(i.scheduled)}</p>}
      <ol className="ps-news">
        {i.updates.toReversed().map((u) => (
          <li key={u.at + u.state}>
            <b>{words[u.state]}</b>
            <time>{stamp(u.at)}</time>
            <p>{u.text}</p>
          </li>
        ))}
      </ol>
      {writes && !isOver(i) && !news && (
        <div className="ps-does">
          {planned ? (
            <button type="button" className="ls-button" onClick={() => set({ state: "maintenance", text: "The maintenance has begun.", only: true, under: "Started early, whoever is told of problems hears of them as usual." })}>
              Start it now
            </button>
          ) : (
            <button type="button" className="ls-button" onClick={() => set({ state: works ? "maintenance" : (next[i.state] ?? i.state), text: "", ...(works && { only: true }) })}>
              Say what's new
            </button>
          )}
          <button type="button" className="ls-button" onClick={() => set({ state: "resolved", text: planned ? "It doesn't take place." : works ? "The maintenance is over." : "Everything works again.", only: true })}>
            {planned ? "Call it off" : "It's over"}
          </button>
        </div>
      )}
      {news && (
        <InPlace verb="Post it" under={news.under} close={() => set(undefined)} save={async (said) => (said("text") ? void (await say(news.state, said("text"))) : "It has to say something")}>
          {!news.only && (
            <Ask what="How it stands">
              <span>
                <Pick label="How it stands" value={news.state} options={ways.map((w) => [w, words[w]] as const)} onChange={(state) => set({ ...news, state })} />
              </span>
            </Ask>
          )}
          <Says label="What to say" value={news.text} />
        </InPlace>
      )}
    </div>
  );
}
