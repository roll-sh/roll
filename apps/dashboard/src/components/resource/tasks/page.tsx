import { useCallback, useState } from "react";
import { CalendarClock, Inbox, Play, Radio } from "lucide-react";
import { notOpen } from "@/lib/not-open";
import { showNotice } from "@/lib/notice";
import { ApiError } from "@/lib/roll-api";
import { usePageAddress } from "../address";
import { refusal } from "../doing";
import { ResourcePage } from "../head";
import { hearing } from "../heard";
import type { Action, KindPage, PageProps } from "../page";
import { noRole } from "../people";
import { Heard, Lost, Say } from "../states";
import { baseOf, OpenTasks, tasksAhead, useDays, useFunctions, useLatest, useSchedules, useTasks, type Tasks } from "./data";
import { Events, OneEvent } from "./events";
import { Failed } from "./failed";
import { First, whereOf } from "./first";
import { Functions, OneFunction } from "./functions";
import { lookOf } from "./look";
import { Messages, OneMessage } from "./messages";
import { Opened, useKeepsOpened } from "./opened";
import { Overview } from "./overview";
import { OneRun } from "./run";
import { Runs } from "./runs";
import { OneSchedule, Schedules } from "./schedules";
import { Settings } from "./settings";
import { blank, Run, type Draft } from "./start";
import { useWent } from "./went";
import { wentOf, whyOf } from "./words";
import "./tasks.css";

/** What an address opens next to its place. */
const ones: Readonly<Partial<Record<string, typeof OneRun>>> = { runs: OneRun, functions: OneFunction, schedules: OneSchedule, events: OneEvent, messages: OneMessage };

function Page({ card, project }: PageProps) {
  const { asked, go } = usePageAddress();
  const base = baseOf(card.ref);
  const functions = useFunctions(base);
  const latest = useLatest(base);
  const schedules = useSchedules(base);
  const keeps = useKeepsOpened(base);
  const [busy, work] = useState<string | null>(null);
  const [wrong, say] = useState<string>();
  const act = useCallback<Tasks["act"]>(async (key, not, run) => {
    const hear = hearing();
    work(key);
    say(undefined);
    try {
      return { got: await run() };
    } catch (e) {
      const it = refusal(e, `${not}. ${whyOf(e)}`, () => void act(key, not, run));
      if (!hear?.(it)) say(it.why);
      return null;
    } finally {
      work(null);
    }
  }, []);

  const { went, follow } = useWent(base, (fn, w) => {
    void latest.again();
    void functions.again();
    const bad = Object.values(w.ended).some((r) => r.status === "failed");
    const says = wentOf(w);
    showNotice({ text: w.ids.length > 1 ? `${fn}: ${says.charAt(0).toLowerCase()}${says.slice(1)}` : `${fn} ${says.charAt(0).toLowerCase()}${says.slice(1)}`, error: bad && !Object.values(w.ended).some((r) => r.status === "completed"), action: { label: "See", run: () => go(w.ids.length > 1 ? { place: "runs", of: fn, show: bad ? "failed" : null, item: null } : { place: "runs", item: w.ids[0] }) } });
  });
  const [draft, begin] = useState<Draft | null>(null);

  const fns = functions.value;
  const One = asked.item ? ones[asked.place ?? ""] : undefined;
  const actions: Action[] = [
    { id: "run", name: "Run a function", icon: Play, letter: "r", shown: true, also: "start invoke test", needs: "change", run: () => begin(blank) },
    { id: "event", name: "Send an event", icon: Radio, letter: "e", also: "trigger", needs: "change", run: () => begin({ ...blank, kind: "event" }) },
    { id: "message", name: "Send a message", icon: Inbox, letter: "m", also: "publish http queue topic", needs: "change", run: () => begin({ ...blank, kind: "message" }) },
    { id: "schedule", name: "New schedule", icon: CalendarClock, letter: "s", also: "cron timer add", needs: "change", run: () => go({ place: "schedules", item: "new" }) },
  ];
  const look = fns && lookOf(fns);
  // Only whoever runs this roll gets an answer from it.
  if ((functions.error instanceof ApiError && functions.error.status === 401) || notOpen(functions.error))
    return <ResourcePage state="Not open to you" tone="quiet" places={{ overview: <Say title={`You can't open ${card.ref === "default" ? "this Tasks" : card.name}`}>Only the people who run this roll can open this one.{noRole(project)}</Say> }} />;
  const page = (
    <ResourcePage
      where={whereOf(base)}
      // What its functions say now: the card's own word can be a minute old.
      state={look?.says ?? (functions.error ? "Can't be read" : undefined)}
      tone={look?.tone ?? (functions.error ? "bad" : undefined)}
      onState={look?.at && (() => go(look.at!))}
      notice={wrong && <Lost clear={() => say(undefined)}>{wrong}</Lost>}
      actions={fns ? actions : []}
      main={fns && <Run asked={draft} ask={begin} />}
      mainNeeds="change"
      beside={fns && One && <One key={asked.item} id={asked.item!} />}
      places={{
        overview: <Heard of={functions} what="its functions">{() => <Start />}</Heard>,
        failed: <Heard of={functions} what="what failed">{() => <Failed />}</Heard>,
        runs: <Heard of={functions} what="its runs">{() => <Runs />}</Heard>,
        schedules: <Heard of={functions} what="its schedules">{() => <Schedules />}</Heard>,
        functions: <Heard of={functions} what="its functions">{() => <Functions />}</Heard>,
        events: <Heard of={functions} what="its events">{() => <Events />}</Heard>,
        messages: <Heard of={functions} what="its messages">{() => <Messages />}</Heard>,
        // Not on a server from before it was written down.
        ...((keeps ?? asked.place === "opened") && { opened: <Heard of={functions} what="who opened something">{() => <Opened />}</Heard> }),
        settings: <Heard of={functions} what="its settings">{() => <Settings />}</Heard>,
      }}
    />
  );
  return <OpenTasks value={fns ? { base, keeps, fns, functions, latest, schedules, busy, act, went, follow, begin } : null}>{page}</OpenTasks>;
}

function Start() {
  const { base, fns, schedules } = useTasks();
  const days = useDays(base, "30d");
  const nothing = !fns.length && schedules.value?.length === 0 && days.value && !days.value.totals.events && !days.value.totals.messages;
  return nothing ? <First /> : <Overview />;
}

export default { Page, before: tasksAhead } satisfies KindPage;
