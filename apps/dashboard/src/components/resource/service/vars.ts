import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { appsApi, VARIABLE_NAME, type Environment, type EnvironmentDiff, type Link, type Pending, type Service, type Variables } from "@/lib/apps-api";
import { env as envPath, PRODUCTION, svc } from "@/lib/apps-services";
import { setKnown, useKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { callQuiet } from "@/lib/roll-api";
import { refreshInventory } from "@/lib/workspace-store";
import { useHere } from "../here";
import { askedFor, bareEnv, type Env } from "./data";
import type { Desk } from "./desk";
import { listed } from "./model";
import { rightsOf, type Rights } from "./rights";
import { doing, envName } from "./words";

/** A variable in one environment, as roll lists it: where it's from and never its value. */
export type Cell = Variables["vars"][number];
export type Column = { slug: string; name: string; env: Env; rights: Rights; store?: Variables["store"] };
/** One name, with what each environment has under it. `null` where it isn't set, undefined where it can't be read. */
export type Var = { name: string; cells: Readonly<Record<string, Cell | null | undefined>>; from: "own" | "link" | "secret" | "roll" };
/** Neighbouring environments that share what they have. */
export type Run = { envs: Column[]; cell: Cell | null | undefined };

/** Set on the service itself, or kept in its own folder of the project's Secrets: changed here either way. */
export const isOwn = (c: Cell | null | undefined, folder: string) => !!c && (c.source === "service" || c.source === "reference" || (c.source === "secret" && c.path === folder));
export const folderOf = (service: string) => `/services/${service}`;

/**
 * Every value of one environment at once, from a press until the next, until something is saved or
 * another environment is chosen, and until this is left. Longer than one value is shown (covered.ts):
 * a list takes its time to read.
 */
function useAll(id: string, env: string) {
  const [values, set] = useState<Readonly<Record<string, string>>>();
  /** An answer that comes after it was covered again isn't shown. */
  const turn = useRef(0);
  const hide = useCallback(() => {
    turn.current++;
    set(undefined);
  }, []);
  useHere(hide);
  useLayoutEffect(() => hide, [id, env, hide]);
  useEffect(() => {
    const hidden = () => document.visibilityState === "hidden" && hide();
    document.addEventListener("visibilitychange", hidden);
    return () => document.removeEventListener("visibilitychange", hidden);
  }, [hide]);
  const show = async () => {
    const mine = ++turn.current;
    try {
      const all = await toDo(`Show all values in ${envName(env)}`, () => appsApi.reveal(id, env));
      if (mine === turn.current) set(all);
    } catch (e) {
      if (mine === turn.current) noticeFailed("Couldn't show them", e);
    }
  };
  return { values, show, hide };
}

type Answers = Readonly<Record<string, Variables | null>>;
/** Every environment's names side by side. Reads roll's own list, which has no values and starts nothing. */
export function useVars(desk: Desk) {
  const { app, can } = desk;
  const { id, name, again } = app;
  const service = app.service.value;
  const envs = useKnown<Env[]>(`${svc(id)}/environments`, { every: 60_000, read: () => callQuiet<Environment[]>(`${svc(id)}/environments`).then((all) => all.map(bareEnv)) });
  const slugs = useMemo(() => {
    const all = (service?.environments ?? []).filter((e) => !e.ephemeral || e.name === name).map((e) => e.name);
    return [...all.filter((e) => e !== PRODUCTION), ...all.filter((e) => e === PRODUCTION)];
  }, [service?.environments, name]);
  const path = `${svc(id)}/variables?of=${slugs.join()}`;
  const answers = useKnown<Answers>(slugs.length ? path : null, {
    every: 30_000,
    read: async () => {
      const all = await Promise.allSettled(slugs.map((e) => callQuiet<Variables>(`${envPath(id, e)}/variables`)));
      const wrong = all.find((a) => a.status === "rejected");
      if (wrong && !all.some((a) => a.status === "fulfilled")) throw wrong.reason;
      return Object.fromEntries(slugs.map((e, i) => { const a = all[i]; return [e, a.status === "fulfilled" ? a.value : null]; }));
    },
  });
  const links = useKnown<Link[]>(`${svc(id)}/links`, { every: 60_000 });
  /** The names whose values differ between neighbours. The server compares; nothing is opened here, and it says nothing to who may not open both. */
  const differ = useKnown<(string[] | null)[]>(slugs.length > 1 ? `${svc(id)}/differ?of=${slugs.join()}` : null, {
    every: 60_000,
    read: () => Promise.all(slugs.slice(1).map((e, i) => callQuiet<EnvironmentDiff>(`${envPath(id, e)}/diff?from=${encodeURIComponent(slugs[i])}`).then((d) => d.variables.differ, () => null))),
  });
  const waits = slugs.filter((e) => service?.environments.find((x) => x.name === e)?.needs_deploy);
  const pending = useKnown<Record<string, Pending | null>>(waits.length ? `${svc(id)}/pending?of=${waits.join()}` : null, {
    every: 30_000,
    read: async () => Object.fromEntries(await Promise.all(waits.map(async (e) => [e, await callQuiet<Pending>(`${envPath(id, e)}/pending`).catch(() => null)] as const))),
  });

  const columns = useMemo<Column[]>(
    () =>
      slugs.flatMap((slug) => {
        const env = envs.value?.find((e) => e.name === slug);
        return env ? [{ slug, name: envName(slug), env, rights: rightsOf(can, env), store: answers.value?.[slug]?.store }] : [];
      }),
    [slugs, envs.value, can, answers.value],
  );
  const vars = useMemo<Var[]>(() => {
    const names = new Map<string, Record<string, Cell | null | undefined>>();
    for (const slug of slugs)
      for (const c of answers.value?.[slug]?.vars ?? []) {
        if (!names.has(c.name)) names.set(c.name, Object.fromEntries(slugs.map((e) => [e, answers.value?.[e] ? null : undefined])));
        names.get(c.name)![slug] = c;
      }
    const folder = folderOf(id);
    return [...names]
      .map(([name, cells]) => {
        const has = Object.values(cells).filter((c): c is Cell => !!c);
        const from: Var["from"] = has.some((c) => isOwn(c, folder)) ? "own" : has[0].source === "link" ? "link" : has[0].source === "roll" ? "roll" : "secret";
        return { name, cells, from };
      })
      .sort((a, b) => (a.name < b.name ? -1 : 1));
  }, [answers.value, slugs, id]);

  const all = useAll(id, name);
  /** Everything here again, and the page and its card with it. */
  const changed = useCallback(async () => {
    all.hide();
    await Promise.all([answers.again(), again(), links.again(), differ.again(), envs.again(), pending.again()]);
    void refreshInventory().catch(() => {});
  }, [all.hide, answers.again, again, links.again, differ.again, envs.again, pending.again]); // eslint-disable-line react-hooks/exhaustive-deps -- the answers themselves change with every read
  const hear = useCallback((env: string, v: Variables) => setKnown<Answers>(path, (was) => ({ ...was, [env]: v })), [path]);
  return { id, service: service?.name ?? "", answers, envs, columns, vars, links, differ, pending, all, changed, hear, desk };
}
export type Vars = ReturnType<typeof useVars>;

/**
 * What the newest deploy of the environment on this page failed without. `done` once all of it is there
 * and nobody deployed since, however it got there: typed here, by a link, or by somebody else.
 */
export function useWanted({ desk: { app }, columns, answers }: Vars) {
  const failed = app.deploys.value?.[0];
  const asks = askedFor(app.deploys.value);
  const set = answers.value?.[app.name]?.vars;
  const at = columns.find((c) => c.slug === app.name);
  const missing = at && set ? asks.filter((name) => !set.some((v) => v.name === name)) : [];
  const lacked = useRef<string>(undefined);
  useEffect(() => {
    if (missing.length) lacked.current = failed?.id;
  });
  const since = !!failed && app.events.value?.some((e) => e.kind === "audit.variables" && e.environment === app.name && e.at > failed.created_at && Array.isArray(e.data.set) && e.data.set.some((n) => asks.includes(n)));
  return { at, failed, missing, done: !!at && !!set && asks.length > 0 && !missing.length && (lacked.current === failed?.id || !!since) };
}
export type Wanted = ReturnType<typeof useWanted>;

/** Whose a link's variable is. */
export const linkOf = (of: Vars, name: string) => of.links.value?.find((l) => l.vars.includes(name));

/** The environments that have the same under a name are one run of it. */
export function runsOf(v: Var, of: Vars): Run[] {
  const runs: Run[] = [];
  of.columns.forEach((c, i) => {
    const cell = v.cells[c.slug];
    const last = runs.at(-1);
    if (last && alike(v.name, last.cell, cell, of.differ.value?.[i - 1])) last.envs.push(c);
    else runs.push({ envs: [c], cell });
  });
  return runs;
}
function alike(name: string, a: Cell | null | undefined, b: Cell | null | undefined, differ: string[] | null | undefined) {
  if (!a || !b) return a === b;
  if (a.source !== b.source || a.path !== b.path || a.file !== b.file || !a.runtime_only !== !b.runtime_only) return false;
  // A link or roll gives each environment its own, by the same rule.
  if (a.source === "link" || a.source === "roll") return true;
  if (a.reference !== undefined) return a.reference === b.reference;
  // Nobody hears whether two sealed ones are the same, and who may open neither hears nothing.
  return a.source === "service" && !a.sealed && !b.sealed && !!differ && !differ.includes(name);
}
export const lacking = (v: Var) => v.from === "own" && Object.values(v.cells).includes(null);

/** `${{ api.URL }}` and nothing beside it: what it points at. */
export function pointsAt(template: string): { service?: string; name: string } | undefined {
  const m = /^\s*\$\{\{\s*(?:([\w-]+)\.)?(\w+)\s*\}\}\s*$/.exec(template);
  return m ? { service: m[1], name: m[2] } : undefined;
}
/** There's nothing to cover in a value that only points at another one. */
export const plain = (value: string) => !!pointsAt(value) || /^roll:\/\/\S+$/.test(value.trim());

/** What somebody typed as a name a shell takes. "stripe key" is STRIPE_KEY. */
export function asName(typed: string): string {
  const t = typed.trim();
  if (!t || VARIABLE_NAME.test(t)) return t;
  return t.replace(/[^A-Za-z0-9_]+/g, "_").replace(/^_+|_+$/g, "").replace(/^(?=\d)/, "_").toUpperCase();
}

type Change = Parameters<typeof appsApi.setVariables>[2];
/** One environment's part of a change. Without `back` it can't be undone: nobody but the server knew what was there. */
export type Part = { env: string; change: Change; back?: Change };

/** The one way this place writes, environment by environment. A save starts nothing by itself, so it says what still has to happen. */
export function useWrite(of: Vars) {
  const { id, columns, changed, hear } = of;
  const [busy, setBusy] = useState(false);
  const nameOf = useCallback((slug: string) => columns.find((c) => c.slug === slug)?.name ?? envName(slug), [columns]);
  const write = useCallback(
    async (parts: readonly Part[], words: { done: string; failed: string }): Promise<boolean> => {
      setBusy(true);
      const made: Part[] = [];
      const asked: string[] = [];
      let wrong: unknown;
      for (const p of parts)
        try {
          const now = await toDo(`${doing(words.failed)} in ${nameOf(p.env)}`, () => appsApi.setVariables(id, p.env, p.change));
          hear(p.env, now);
          if (now.request) asked.push(p.env);
          else made.push(p);
        } catch (e) {
          wrong = e;
          break;
        }
      await changed();
      setBusy(false);
      if (wrong) {
        const left = parts.slice(made.length + asked.length).map((p) => nameOf(p.env));
        noticeFailed(words.failed + (made.length + asked.length ? ` in ${listed(left)}` : ""), wrong);
        return false;
      }
      const undo = async () => {
        try {
          for (const p of made) hear(p.env, await toDo(`Undo it in ${nameOf(p.env)}`, () => appsApi.setVariables(id, p.env, p.back!)));
          showNotice({ text: "Undone" });
        } catch (e) {
          noticeFailed("Couldn't undo it", e);
        }
        void changed();
      };
      showNotice({
        text: [made.length > 0 && words.done, asked.length > 0 && `Waiting for approval in ${listed(asked.map(nameOf))}`].filter(Boolean).join(". "),
        action: made.length && made.every((p) => p.back) ? { label: "Undo", run: () => void undo() } : undefined,
      });
      return true;
    },
    [id, hear, changed, nameOf],
  );
  return { write, busy, nameOf };
}

export type Neighbour = { id: string; name: string; vars: string[]; /** Its own variables that point at another service's, as written. */ points: string[] };
/** The project's other services and the names they have, for pointing at one and for saying who points here. No value is read. */
export function useNeighbours({ app, project }: Desk, on: boolean) {
  return useKnown<Neighbour[]>(on ? `/v1/apps/services?beside=${app.id}&env=${app.name}` : null, {
    every: 120_000,
    read: async () => {
      const all = (await callQuiet<Service[]>(`/v1/apps/services?project=${encodeURIComponent(project.id)}`)).filter((s) => s.id !== app.id && s.project === project.id);
      return Promise.all(
        all.map(async (s) => {
          const { vars } = await callQuiet<Variables>(`${envPath(s.id, app.name)}/variables`).catch(() => ({ vars: [] as Cell[] }));
          return { id: s.id, name: s.name, vars: vars.map((v) => v.name), points: vars.flatMap((v) => (v.reference ? [v.reference] : [])) };
        }),
      );
    },
  });
}
/** Which of them has something that points at this one's `name`. */
export const pointing = (all: readonly Neighbour[], service: string, name: string) => all.filter((n) => n.points.some((t) => new RegExp(`\\$\\{\\{\\s*${service}\\.${name}\\s*\\}\\}`).test(t)));

/** Who changed it last in these environments, and when: the service's own log, as far back as it was read. */
export function lastChange({ desk }: Vars, name: string, envs: readonly string[]) {
  const has = (v: unknown) => Array.isArray(v) && v.includes(name);
  const e = desk.app.events.value?.find((e) => e.kind === "audit.variables" && !!e.environment && envs.includes(e.environment) && (has(e.data.set) || has(e.data.unset) || has(e.data.seal)));
  return e && { at: e.at, who: desk.who(typeof e.data.actor === "string" ? e.data.actor : null), sealed: !has(e.data.set) && has(e.data.seal) };
}

/** Opens one value. The server gives them all at once, and the rest is dropped here. */
export async function openValue(id: string, env: string, name: string): Promise<string> {
  const all = await toDo(`Show ${name} in ${envName(env)}`, () => appsApi.reveal(id, env));
  if (!Object.hasOwn(all, name)) throw new Error("it's sealed, or it reads one that is");
  return all[name];
}
