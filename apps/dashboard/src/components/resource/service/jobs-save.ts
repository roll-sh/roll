import { appsApi, type CronRun, type Job, type Scheduled, type Service } from "@/lib/apps-api";
import { svc } from "@/lib/apps-services";
import { saving, setKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { refusal } from "../doing";
import type { Desk } from "./desk";
import { hearing } from "./settings-save";
import { refusalOf } from "./words";

const NONE: readonly Scheduled[] = [];
type Once = Parameters<typeof appsApi.startJob>[2];

/** What's done with jobs: run one, stop one, and change what runs by itself. */
export function useDoing(desk: Desk) {
  const { app, go } = desk;
  const { id, name, at } = app;
  const set = app.service.value?.run.schedules ?? NONE;
  /**
   * One schedule becomes `to`, or goes. The server takes all of them at once, so it's put into what's set by then:
   * undoing a change leaves what was added after it. Shown at once, and put back where the server says no.
   */
  const put = async (called: string, to: Scheduled | undefined, at = Infinity) => {
    const turn = (all: readonly Scheduled[], one: Scheduled | undefined, i: number) =>
      !one ? all.filter((s) => s.name !== called) : all.some((s) => s.name === called) ? all.map((s) => (s.name === called ? one : s)) : [...all.slice(0, i), one, ...all.slice(i)];
    let was: readonly Scheduled[] | undefined;
    const show = (one: Scheduled | undefined, i: number) =>
      setKnown<Service>(svc(id), (s) => {
        was ??= s.run.schedules ?? NONE;
        return { ...s, run: { ...s.run, schedules: turn(s.run.schedules ?? NONE, one, i) } };
      });
    show(to, at);
    // Undo may be pressed on another page, where it isn't kept any more.
    const before = was ?? (await appsApi.service(id)).run.schedules ?? NONE;
    try {
      await saving(svc(id), () => toDo("Change what runs on a schedule", () => appsApi.update(id, { run: { schedules: turn(before, to, at) } })));
    } catch (e) {
      const i = before.findIndex((s) => s.name === called);
      show(before[i], i);
      throw e;
    }
    void app.again();
  };
  const save = async (called: string, to: Scheduled | undefined, say: string) => {
    const i = set.findIndex((s) => s.name === called);
    await put(called, to);
    showNotice({ text: say, action: { label: "Undo", run: () => void put(called, set[i], i < 0 ? undefined : i).catch((e) => noticeFailed("Couldn't put it back", e)) } });
  };
  return {
    set,
    /** Runs it now, and opens it. `of` is the schedule whose command it is: one the server keeps apart from its runs stands with those somebody ran. */
    run: async (body: Once, of?: string) => {
      const job = await appsApi.startJob(id, name, body);
      setKnown<Job[]>(`${at}/jobs`, (all) => [job, ...all]);
      go(of && !job.actor ? { item: of, run: job.id } : { item: job.id, run: null });
      void app.again();
    },
    /** Runs a schedule now, as what's live has it. */
    now: async (called: string) => {
      const state = await appsApi.runSchedule(id, name, called);
      app.show({ schedules: app.env.value?.schedules?.map((s) => (s.name === called ? state : s)) });
      go({ item: called, run: state.calling ? null : (state.last?.job ?? null) });
    },
    stop: (kind: "job" | "run", ran: string) => app.act<Job | CronRun>("stop:" + ran, "Couldn't stop it", () => (kind === "job" ? appsApi.cancelJob(id, name, ran) : appsApi.cancelRun(id, name, ran))),
    add: (s: Scheduled) => save(s.name, s, `${s.name} starts with the next deploy`),
    /** Refused, the field that was changed says why. */
    change: function change(to: Scheduled) {
      const hear = hearing();
      save(to.name, to, "It counts from the next deploy").catch((e) => {
        if (!hear?.(refusal(e, refusalOf(e).replace(/([^.!?])$/, "$1."), () => change(to)))) noticeFailed("Couldn't change it", e);
      });
    },
    remove: async (s: Scheduled, live: boolean) => {
      try {
        await save(s.name, undefined, live ? `${s.name} was taken away. It still runs until the next deploy.` : `${s.name} was taken away`);
        go({ item: null, run: null }, true);
      } catch (e) {
        noticeFailed("Couldn't take it away", e);
      }
    },
  };
}
export type Doing = ReturnType<typeof useDoing>;
