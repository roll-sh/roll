import { useMemo } from "react";
import { appsApi, ENV_RUN_FIELDS, type EnvironmentPut, type EnvRunField, type Link, type NewService, type Reset, type Run, type Service, type Source, type Variables } from "@/lib/apps-api";
import { env as envPath, PRODUCTION, svc } from "@/lib/apps-services";
import { saving, setKnown } from "@/lib/known";
import { noticeOver, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { refreshInventory } from "@/lib/workspace-store";
import { nextOf, refusal, reworded } from "../doing";
import { heard, hearing } from "../heard";
import { useKept } from "../settings";
import type { Env } from "./data";
import type { Desk } from "./desk";
import { fieldName, listed } from "./model";
import { envName, refusalOf } from "./words";

/** `now` over `was`; null takes a setting away. */
const over = <T extends object>(was: T, now: Reset<T>) =>
  Object.fromEntries(Object.entries({ ...was, ...now }).filter(([, v]) => v !== null && v !== undefined)) as T;
/** What `now` changes, as it is before. */
const before = <T extends object>(was: T, now: Reset<T>) => Object.fromEntries(Object.keys(now).map((k) => [k, was[k as keyof T] ?? null])) as Reset<T>;

type Size = Pick<Run, EnvRunField>;
type Own = { /** What Undo sends, where that isn't what the environment says of itself. */ was?: EnvironmentPut; /** It deletes something, and Undo would bring none of it back. */ gone?: boolean; /** What's on screen until the server answers, where the answer has other names. */ shown?: Partial<Env> };

export { heard, hearing };

/** The same outside Settings, where what's saved is said by the page's own notice. */
export function useNoticed(): ReturnType<typeof useKept> {
  return useMemo(() => {
    const keep = (text = "Saved", undo?: () => void) => showNotice({ text, action: undo && { label: "Undo", run: undo } });
    const save: ReturnType<typeof useKept>["save"] = async (run, how = {}) => {
      const { say = "Saved", undo, undone, back, refused = hearing() } = how;
      try {
        await run();
        keep(typeof say === "string" ? say : say(), undo && (() => void save(undo, { say: undone ?? "Undone" })));
      } catch (e) {
        back?.();
        const it = refusal(e, `Not saved. ${refusalOf(e).replace(/([^.!?])$/, "$1.")}`, () => void save(run, { ...how, refused }));
        if (!refused?.(it)) showNotice({ text: it.why, error: true, action: { label: nextOf(it), run: it.again } });
      }
    };
    return { kept: null, keep, save, done: noticeOver };
  }, []);
}

export type Settings = ReturnType<typeof useSettings>;
/** What its settings are and how one is changed: shown at once, saved behind that, and put back by Undo. */
export function useSettings(desk: Desk, how = useKept) {
  const kept = how();
  const { app, rights } = desk;
  const [service, env] = [app.service.value!, app.env.value!];
  const [ofService, ofEnv] = [svc(app.id), envPath(app.id, app.name)];
  const own = env.run ?? {};
  /** What every environment runs with, unless it has its own. */
  const shared = env.name === PRODUCTION;

  function change<T>(path: string, show: (x: T) => void, send: (x: T) => Promise<unknown>, to: T, was: T, say?: string, title = `Change ${service.name}'s settings`, gone = false) {
    const go = async (x: T) => {
      show(x);
      await saving(path, () => toDo(title, () => send(x))).catch((e) => {
        throw reworded(e, refusalOf(e));
      });
      void app.again();
      void refreshInventory().catch(() => {});
    };
    return kept.save(() => go(to), { say, undo: gone ? undefined : () => go(was), back: () => show(was) });
  }
  /** What the sign-in dialog says it's for, when one of these asks for it. */
  const about = (fields: object, whose: string) => (Object.keys(fields).length > 2 ? `Change ${whose}'s settings` : `Change ${listed(Object.keys(fields).map((f) => `"${fieldName(f)}"`))} in ${whose}`);
  const part = <K extends "run" | "build">(k: K, to: Reset<Service[K]>, say?: string, gone?: boolean) =>
    change(ofService, (x) => setKnown<Service>(ofService, (s) => ({ ...s, [k]: over(s[k] as object, x) })), (x) => appsApi.update(app.id, { [k]: x }), to, before(service[k], to), say, about(to, service.name), gone);
  const put = (to: EnvironmentPut, say?: string, { was, shown, gone }: Own = {}) => {
    const now = env as Record<string, unknown>;
    // A switch that was never touched isn't in the answer: it's the other way round then.
    const back = was ?? (Object.fromEntries(Object.entries(to).map(([k, v]) => [k, now[k] ?? (typeof v === "boolean" ? !v : null)])) as EnvironmentPut);
    const first = env;
    const show = (x: EnvironmentPut) => app.show(x === to ? (shown ?? (Object.fromEntries(Object.entries(x).map(([k, v]) => [k, v ?? undefined])) as Partial<Env>)) : (Object.fromEntries(Object.keys({ ...to, ...shown }).map((k) => [k, first[k as keyof Env]])) as Partial<Env>));
    return change(ofEnv, show, (x) => appsApi.putEnvironment(app.id, app.name, x), to, back, say, about(to, envName(app.name)), gone);
  };
  /** What isn't a setting to put back: a login, a deploy address. */
  const act = (run: () => Promise<unknown>, say: string | (() => string), title: string) =>
    kept.save(async () => {
      await toDo(title, run);
      void app.again();
      void refreshInventory().catch(() => {});
    }, { say });
  /** Production's size is the service's, which the others start from. One that's changed anywhere else is that environment's own. */
  const alone = (to: Reset<Size>) => !shared || Object.keys(to).some((k) => k in own);
  const size = (to: Reset<Size>, say?: string) => {
    if (!alone(to)) return part("run", to, say);
    const back = before(own as Partial<Size>, to as Reset<Partial<Size>>);
    const send = (run: object) => ({ run }) as EnvironmentPut;
    put(send(to), say, { was: send(back), shown: { run: over(own as Size, to) } });
  };

  return {
    desk,
    kept,
    service,
    env,
    /** As this environment runs it. */
    run: { ...service.run, ...env.run } as Run,
    own,
    shared,
    may: { ...rights, size: alone({}) || ENV_RUN_FIELDS.some((k) => k in own) ? rights.deploy : rights.service },
    build: (to: Reset<Service["build"]>, say?: string) => part("build", to, say),
    /** `gone`: what it deletes doesn't come back, so it offers no Undo. */
    start: (to: Reset<Run>, say?: string, gone?: boolean) => part("run", to, say, gone),
    size,
    put,
    /** What was written into it, which isn't kept with the rest of it: whoever shows it holds it. */
    written: <T extends EnvironmentPut>(show: (x: T) => void, to: T, was: T, say?: string) => change(ofEnv, show, (x) => appsApi.putEnvironment(app.id, app.name, x), to, was, say, about(to, envName(app.name))),
    act,
    source: (to: Source, say?: string) => change(ofService, (source) => setKnown<Service>(ofService, (s) => ({ ...s, source })), (source) => appsApi.update(app.id, { source }), to, service.source, say, `Change where ${service.name} comes from`),
    name: (to: string) => change(ofService, (name) => setKnown<Service>(ofService, (s) => ({ ...s, name })), (name) => appsApi.update(app.id, { name }), to, service.name, `It's called ${to}`, `Rename ${service.name}`),
  };
}

/** A name nobody has yet: `api-copy`, then `api-copy-2`. */
export function copyName(name: string, taken: ReadonlySet<string>): string {
  for (let i = 1; i < 100; i++) {
    const end = i === 1 ? "-copy" : `-copy-${i}`;
    const next = name.slice(0, 32 - end.length).replace(/-+$/, "") + end;
    if (!taken.has(next)) return next;
  }
  return name;
}
type Values = { cells: readonly Variables["vars"][number][]; values: Readonly<Record<string, string>> };
/** What a copy is made with: where it comes from, its settings, what it uses, and its own variables where they were opened for it. A sealed one can't be. */
export function copyOf(s: Service, name: string, links: readonly Link[], own?: Values): NewService {
  const variables = Object.fromEntries((own?.cells ?? []).flatMap((c) => (c.sealed ? [] : c.reference ? [[c.name, c.reference]] : c.name in own!.values ? [[c.name, own!.values[c.name]]] : [])));
  return {
    project: s.project,
    name,
    source: s.source,
    build: s.build,
    run: s.run,
    ...(links.length && { links: links.map(({ kind, ref, prefix, indices, access }) => ({ kind, ref, prefix, ...(indices && { indices }), ...(access && { access }) })) }),
    ...(Object.keys(variables).length && { variables }),
  };
}
