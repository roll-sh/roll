import { useEffect, useState } from "react";
import { ArrowLeft, Check, Clock, X } from "lucide-react";
import { Link } from "@/components/link";
import { Connecting } from "@/components/loading";
import { useLeaveGuard } from "@/lib/drafts";
import { useKnown } from "@/lib/known";
import { showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { canRotate, findSecret, needsApproval, SECRET_KEY, secretsApi, SecretsError, type ChangeRequest, type Found, type Place } from "@/lib/secrets-api";
import { workspaceApi, type ProjectCan } from "@/lib/workspace-api";
import { useWorkspace } from "@/lib/workspace-store";
import { usePageAddress } from "../address";
import { canOf, type PageProps } from "../page";
import { AskAdmins } from "../people";
import { Panel, Typed, Unread } from "../values";
import { useCame } from "./came";
import { idOf, useFolders, type Project, type Secret } from "./data";
import { against, startsOn, theOld, type Old } from "./elsewhere";
import { beganNow, replacing, spotOf, useReplaced, useRound, type Mark } from "./round";
import { listed, many, upper } from "./words";

type Row = { id: string; p: Place; here: boolean; /** roll makes the new one itself. */ turns: boolean; /** Why it stays as it is. */ stays?: string; fp?: string; /** When that was written. */ at?: number };
type Went = { is: "busy" | "done" | "waits" | "kept" | "bad"; says: string; ask?: ChangeRequest; who?: string[] };
const sayMark = (m: Mark): Went => ({
  is: m.is,
  says: m.is === "done" ? "Replaced" : { open: "Waits for approval", approved: "Approved, not applied yet", rejected: "Turned down", closed: "Taken back", stale: "Too late to apply", applied: "Replaced" }[m.ask!.state],
  ask: m.ask,
  who: m.who,
});
const searched = (key: string) => `/v1/secrets/search?key=${encodeURIComponent(key)}`;

/** What whoever looks may change in the other projects that have it, asked of each one. */
function useMay(places: readonly Place[] | undefined, here: string) {
  const { projects } = useWorkspace();
  const ids = [...new Set((places ?? []).map((p) => p.project))].filter((id) => id !== here).sort();
  const said = useKnown<Record<string, ProjectCan | null>>(places ? `secrets-may:${ids.join()}` : null, {
    read: async () => Object.fromEntries(await Promise.all(ids.map(async (id) => [id, await workspaceApi.can(id).catch(() => null)] as const))),
  });
  return (p: Place): boolean | undefined => {
    if (!said.value) return undefined;
    const can = said.value[p.project];
    return !!can && canOf("secrets", projects.find((x) => x.id === p.project)?.role, can, "secrets").in({ name: p.environment }).change;
  };
}

/** One new value for a name wherever it is, in this project and the others: what somebody needs when it leaked. */
export function Everywhere({ name, of, project, back, close }: Pick<PageProps, "project"> & { name: string; of: Project; back?: () => void; close: () => void }) {
  const came = useCame(project.id, of.secrets);
  const found = useKnown<Found>(searched(name), { read: () => findSecret(name) });
  const may = useMay(found.value?.places, project.id);
  // What it is here is said by its folder, so those it's in are read first.
  const known = useFolders(of, (found.value?.places ?? []).flatMap((p) => (p.project === project.id ? [p.path] : [])));
  const heard = useRound(name, found.value?.places, project.id);
  const [value, setValue] = useState("");
  useLeaveGuard(!!value);
  const [turned, turn] = useState<readonly string[]>([]);
  const [went, setWent] = useState<Readonly<Record<string, Went>>>({});
  /** While it runs, what the list looked like before: nothing comes and goes under somebody's eyes. */
  const [during, setDuring] = useState<{ did: boolean; typed: boolean; boxes: ReadonlySet<string> }>();
  const busy = !!during;
  const [opened] = useState(Date.now);
  /** When the last of them was tried here: what roll said before that is older than what's known. */
  const [ran, setRan] = useState(0);
  /** What it was before anything was replaced: a new value has another fingerprint, and what leaked is gone from Health. */
  const [before, setBefore] = useState<{ start: ReadonlySet<string>; old: Old; leaked: boolean; /** The value that replaced the last one leaked too: it all starts again. */ anew: boolean }>();
  const round = before?.anew && heard.at < (ran || Infinity) ? undefined : heard.value?.round;

  const all = (found.value?.places ?? []).map((p): Row & { may?: boolean } => {
    const here = p.project === project.id;
    const cell = here ? of.secrets.find((s) => s.id === idOf(p.path, p.key))?.cells[p.environment] : undefined;
    const link = cell?.personal ? undefined : cell?.link;
    const stays = link && !canRotate(link) ? `Comes from ${came.name(link)}` : cell?.reference ? "Follows another secret" : undefined;
    return { id: spotOf(p), p, here, turns: p.linked && !stays, stays, fp: cell && !cell.personal && !link ? cell.fp : undefined, at: cell?.updated_at, may: here ? of.may(p.environment) : may(p) };
  });
  const rows = all.filter((r) => r.may);
  const spot = (r: Row) => ({ id: r.id, here: r.here, env: r.p.environment, path: r.p.path, fp: r.fp });
  if (!before && found.value && (known || of.missed) && (heard.at >= opened || heard.error) && (of.health.value || of.health.error)) {
    const leaked = (of.health.value ?? []).filter((f) => f.issue === "leaked" && !f.dismissed && f.key === name).map((f) => ({ env: f.environment, path: f.path }));
    // Of every place here, also those somebody may not change: the one that leaked may be one.
    const spots = all.map(spot);
    const was = heard.value?.round;
    const anew = leaked.length > 0 && !!was && !was.live;
    // What's being replaced already isn't started again.
    setBefore({ start: was && !anew ? new Set() : startsOn(spots, leaked), old: theOld(spots, leaked), leaked: leaked.length > 0, anew });
  }
  const now = (r: Row): Went | undefined => {
    const m = round?.by.get(r.id);
    const w = went[r.id];
    if (!m || (w && (heard.at < ran || w.is === "bad" || w.is === "busy"))) return w && m?.ask && m.ask.id === w.ask?.id ? { ...w, who: m.who } : w;
    // Put back after the new one went in: a list read before that has the old one too.
    return m.is === "done" && r.fp && round!.was.has(r.fp) && (r.at ?? 0) > m.at ? { is: "kept", says: "Has the old one again" } : sayMark(m);
  };
  const old: Old = { at: before?.old.at ?? new Set(), fps: new Set([...(before?.old.fps ?? []), ...(round?.was ?? [])]), all: before?.leaked ? before.old.all : !!round?.was.size };
  const compared = (r: Row) => ({ same: "Still has the old one", other: "Its own value", unknown: "Can't tell if it's the same" })[against(spot(r), old)];
  const on = (r: Row) => !r.stays && !!before?.start.has(r.id) !== turned.includes(r.id);
  const settled = (r: Row) => now(r)?.is === "waits" || (now(r)?.is === "done" && !!went[r.id]);
  const left = rows.filter((r) => on(r) && !settled(r));
  const typed = during?.typed ?? left.some((r) => !r.turns);
  const shut = new Set(all.filter((r) => r.may === false && !r.here).map((r) => r.p.project)).size;
  const groups = [...new Set(rows.map((r) => r.p.project))].sort((a, b) => Number(b === project.id) - Number(a === project.id));

  // The old one may be ended once no place needs it any more, and not a moment before.
  const own = all.filter((r) => !r.stays && !r.p.linked);
  const holds = own.filter((r) => (now(r) ? ["waits", "kept", "bad", "busy"].includes(now(r)!.is) : against(spot(r), old) === "same"));
  const unsure = own.filter((r) => !now(r) && against(spot(r), old) === "unknown");
  const did = during ? during.did : all.some((r) => now(r) && now(r)!.is !== "bad");
  // Once it ran, a box is only where it can be tried again, or where the old one may still be.
  const boxed = (r: Row) => during?.boxes.has(r.id) ?? (!did || (!["waits", "done"].includes(now(r)?.is ?? "") && !r.stays && (holds.some((h) => h.id === r.id) || unsure.some((u) => u.id === r.id))));
  // With one project the environment says it. With more, each is named with its own.
  const named = new Set(all.map((r) => r.p.project)).size > 1;
  const placed = (those: readonly Row[]) => {
    if (!named) return listed(those.map((r) => envName(r.p, r.here)));
    const by = new Map<string, string[]>();
    for (const r of those) by.set(envName(r.p, r.here), [...(by.get(envName(r.p, r.here)) ?? []), `in ${r.p.project_name}`]);
    return listed([...by].map(([env, projects]) => `${env} ${listed(projects)}`));
  };

  const replace = async ({ p, here, turns }: Row, began: string): Promise<Went> => {
    const api = secretsApi(p.project);
    const where = `${here ? "" : p.project_name + ", "}${envName(p, here)}`;
    try {
      if (turns) {
        await toDo(`Rotate ${p.key} in ${where}`, () => api.rotate(p.environment, p.key, p.path));
        return { is: "done", says: "roll made a new one" };
      }
      // What another project's name follows isn't in what was found.
      if (!here && (await api.secret(p.environment, p.key, p.path, "shared")).references.length) return { is: "bad", says: "It follows another secret, so it stays as it is" };
      const batch = { path: p.path, message: replacing(p.key, began), ops: [{ op: "set" as const, key: p.key, value, if_version: p.version }] };
      try {
        await toDo(`Replace ${p.key} in ${where}`, () => api.batch(p.environment, batch));
        return { is: "done", says: "Replaced" };
      } catch (e) {
        if (!needsApproval(e)) throw e;
        const ask = await toDo(`Ask to replace ${p.key} in ${where}`, () => api.openRequest(p.environment, batch));
        return { is: "waits", says: "Waits for approval", ask };
      }
    } catch (e) {
      return { is: "bad", says: e instanceof SecretsError && e.code === "stale" ? "Somebody changed it just now. Look at it first" : e instanceof Error ? e.message : String(e) };
    }
  };
  const envName = (p: Place, here: boolean) => (here && of.envs.find((e) => e.slug === p.environment)?.name) || upper(p.environment);
  const run = async () => {
    if (busy || !left.length || (typed && !value)) return;
    setDuring({ did, typed, boxes: new Set(rows.filter(boxed).map((r) => r.id)) });
    setRan(Infinity);
    // One more place of the same round, or another new value: then what has the last one still has to get this.
    const began = round && !left.some((r) => round.by.get(r.id)?.is === "done") ? round.began : beganNow();
    let bad = 0, waits = 0;
    // One after the other: what doesn't work in one place doesn't stop the others.
    for (const r of left) {
      setWent((w) => ({ ...w, [r.id]: { is: "busy", says: "One moment…" } }));
      const now = await replace(r, began);
      if (now.is === "bad") bad++;
      if (now.is === "waits") waits++;
      setWent((w) => ({ ...w, [r.id]: now }));
    }
    setDuring(undefined);
    of.changed();
    // One that was being read already may have missed the last of them, so only the one after it counts.
    void heard.again().then(() => (setRan(Date.now()), heard.again()));
    if (bad) return showNotice({ text: `${name} wasn't replaced in ${many(bad, "place")}`, error: true });
    setValue("");
    turn((t) => t.filter((id) => !left.some((r) => r.id === id && !before?.start.has(id))));
    const done = left.length - waits;
    showNotice({ text: [done > 0 && `${name} was replaced in ${many(done, "place")}`, waits > 0 && (done ? `${waits} ${waits === 1 ? "waits" : "wait"} for approval` : `Replacing ${name} waits for approval`)].filter(Boolean).join(", ") });
  };
  const over = did && !left.length;

  return (
    <Panel
      title={
        back ? (
          <button type="button" className="sk-up" title="Back" onClick={back}>
            <ArrowLeft />
            <code>{name}</code>
          </button>
        ) : (
          <code title={name}>{name}</code>
        )
      }
      close={close}
    >
      {!found.value || !before ? (
        <div className="sk-scroll">{found.error ? <Unread what="where it is" error={found.error} again={found.again} /> : <Connecting shape="lines" label="Looking in every project" />}</div>
      ) : (
        <form
          className="sk-scroll sk-add"
          onKeyDown={(e) => {
            if (e.key !== "Escape" || e.defaultPrevented) return;
            e.preventDefault();
            (back ?? close)();
          }}
          onSubmit={(e) => {
            e.preventDefault();
            void run();
          }}
        >
          {!over && (typed || !left.length) && rows.some((r) => !r.turns && !r.stays) && (
            <div className="sk-field">
              <span>New value</span>
              <Typed auto value={value} set={setValue} label="New value" placeholder="Make a new one where it came from" enter={() => void run()} />
            </div>
          )}
          {groups.map((g) => {
            const those = rows.filter((r) => r.p.project === g);
            return (
              <section key={g} className="sk-sent">
                <h3>{those[0].p.project_name}</h3>
                <ul className="sk-pasted">
                  {those.map((r) => {
                    const w = left.includes(r) && now(r)?.is === "done" ? undefined : now(r);
                    const where = (
                      <span title={r.p.path === "/" ? undefined : `In ${r.p.path.slice(1)}`}>
                        {envName(r.p, r.here)}
                        {r.p.path !== "/" && <em>{r.p.path.slice(1)}</em>}
                      </span>
                    );
                    return (
                      <li key={r.id} data-off={(!on(r) && !w) || undefined} data-wrong={w?.is === "bad" || undefined}>
                        {boxed(r) ? (
                          <label>
                            <input type="checkbox" checked={on(r) || w?.is === "waits" || w?.is === "done"} disabled={busy || !!r.stays || w?.is === "waits" || w?.is === "done"} onChange={() => turn(turned.includes(r.id) ? turned.filter((x) => x !== r.id) : [...turned, r.id])} />
                            {where}
                          </label>
                        ) : (
                          <div className="sk-spot" data-in={those.some(boxed) || undefined}>
                            {where}
                          </div>
                        )}
                        <span role={w ? "status" : undefined}>
                          {w?.is === "done" && <Check />}
                          {w?.is === "waits" && <Clock />}
                          {w?.is === "kept" && <X />}
                          {w ? upper(w.says) : (r.stays ?? (r.turns ? "roll makes a new one" : !on(r) && (before.leaked || did) ? compared(r) : ""))}
                        </span>
                      </li>
                    );
                  })}
                </ul>
              </section>
            );
          })}
          {!rows.length && all.every((r) => r.may !== undefined) && <p className="sk-note">{all.length ? `You can't change ${name} anywhere it is.` : `${name} isn't set anywhere you can look.`}</p>}
          {rows.length > 0 && !did && (shut > 0 || found.value.truncated) && (
            <p className="sk-note">
              {shut > 0 && `Also in ${many(shut, "project")} where you can't change it. `}
              {found.value.truncated && "There are more places than fit here. Do these first, then look again."}
            </p>
          )}
          {did && <EndIt holds={holds.map((r) => ({ ...r, now: now(r) }))} unsure={unsure} placed={placed} />}
          <div className="sk-actions">
            {over ? (
              <button type="button" className="sk-button sk-primary" autoFocus onClick={back ?? close}>
                {holds.length ? "Close" : "Done"}
              </button>
            ) : (
              rows.length > 0 && (
                <button className="sk-button sk-primary" disabled={busy || !left.length || (typed && !value)}>
                  {busy ? "Replacing…" : Object.values(went).some((w) => w.is === "bad") ? `Try ${many(left.length, "place")} again` : `Replace in ${many(left.length, "place")}`}
                </button>
              )
            )}
          </div>
        </form>
      )}
    </Panel>
  );
}

type Holds = Row & { may?: boolean; now?: Went };
/** Where a secret's new value stands, while somebody still has to do something: read only when it was replaced lately. */
export function useLeft(project: string, s: Secret, of: Project) {
  const did = useReplaced(project, s, of);
  const found = useKnown<Found>(did ? searched(s.key) : null, { read: () => findSecret(s.key) });
  return useRound(s.key, did ? found.value?.places : undefined, project).value?.round;
}

/** What's left after a new value went in: ending the old one, but only once nothing starts with it any more. */
function EndIt({ holds, unsure, placed }: { holds: readonly Holds[]; unsure: readonly Row[]; placed: (those: readonly Row[]) => string }) {
  const { go } = usePageAddress();
  const look = unsure.length > 0 && `Can't tell if ${placed(unsure)} ${unsure.length === 1 ? "has" : "have"} it too.`;
  if (!holds.length)
    return (
      <div className="sk-still" role="status">
        <p>
          {look ? `${look} Look there first, then end the old one where it came from. It works until then.` : "Every place you see here has the new one. One thing is left: end the old one where it came from. It works until then."}
        </p>
      </div>
    );
  return (
    <div className="sk-still" role="status">
      <p>
        <b>Don't end the old one yet.</b> {upper(placed(holds))} still {holds.length === 1 ? "has" : "have"} it.
      </p>
      <ul>
        {holds.map((r) => {
          const c = r.now?.ask;
          const yes = !!c && c.state === "open" && c.waiting_on_you && c.may_review !== false;
          const others = r.now?.who ?? [];
          const says =
            r.now?.is === "busy"
              ? r.now.says
              : r.now?.is === "bad"
                ? "It didn't work there"
                : r.now?.is === "kept"
                  ? c
                    ? `${r.now.says}, so it keeps the old one`
                    : r.now.says
                  : c?.state === "approved"
                    ? "Approved. Somebody has to apply it"
                    : r.now
                      ? yes
                        ? "Waits for your approval"
                        : others.length
                          ? `${others.length > 3 ? `${others.slice(0, 2).join(", ")} or another admin` : others.join(" or ")} can approve it`
                          : "Waits for somebody's approval"
                      : r.may
                        ? "Tick it to replace it there too"
                        : "You can't change it there";
          return (
            <li key={r.id}>
              <div>
                {upper(placed([r]))}
                <small>
                  {says}
                  {!r.now && !r.may && r.here && (
                    <>
                      . <AskAdmins environment={{ name: r.p.environment }} />
                    </>
                  )}
                </small>
              </div>
              {c &&
                (r.here ? (
                  <button type="button" className="sk-button sk-outline" onClick={() => go({ everywhere: null, item: null, ask: `${r.p.environment}:${c.id}` })}>
                    {yes ? "Look" : "Open"}
                  </button>
                ) : (
                  <Link className="sk-button sk-outline" href={`/dashboard/projects/${encodeURIComponent(r.p.project)}?card=secrets&ask=${encodeURIComponent(`${r.p.environment}:${c.id}`)}`}>
                    {yes ? "Look" : "Open"}
                  </Link>
                ))}
            </li>
          );
        })}
      </ul>
      {look && <p>{look}</p>}
    </div>
  );
}

/** Under what was found here: the same words in the other projects. Asked once somebody stops typing. */
export function InOthers({ query, of, project, none }: { query: string; of: Pick<Project, "half" | "secrets">; project: string; /** Nothing was found here. */ none: boolean }) {
  const { projects } = useWorkspace();
  const { go } = usePageAddress();
  // Names are searched from their start, and as they're written: nearly all are in capitals.
  const wants = query.trim().replace(/\*+$/, "").toUpperCase();
  const [asks, ask] = useState("");
  useEffect(() => {
    const t = setTimeout(() => ask((of.half || projects.length > 1) && wants.length > 1 && SECRET_KEY.test(wants) ? wants + "*" : ""), 500);
    return () => clearTimeout(t);
  }, [wants, projects.length, of.half]);
  const found = useKnown<Found>(asks ? searched(asks) : null, { read: () => findSecret(asks) });
  const says = none && <p className="sk-none">Nothing matches “{query.trim()}”{asks === wants + "*" && found.value && !found.value.places.some((p) => p.project !== project) ? ", here or in your other projects" : ""}</p>;
  if (asks !== wants + "*" || !found.value) return says || null;
  const rows = new Map<string, Place & { envs: string[] }>();
  for (const p of found.value.places) {
    // What's here stands in the list above, unless its folder wasn't read.
    if (p.project === project && (!of.half || of.secrets.some((s) => s.id === idOf(p.path, p.key)))) continue;
    const id = p.project + idOf(p.path, p.key);
    const row = rows.get(id);
    if (row) row.envs.push(p.environment);
    else rows.set(id, { ...p, envs: [p.environment] });
  }
  if (!rows.size) return says || null;
  return (
    <>
      {![...rows.values()].some((p) => p.project === project) && says}
      <section className="sk-others">
        <h3>{of.half ? "Elsewhere" : "In other projects"}</h3>
        {[...rows].sort(([, a], [, b]) => Number(b.project === project) - Number(a.project === project)).slice(0, 20).map(([id, p]) => (
          <div key={id}>
            <Link href={`/dashboard/projects/${encodeURIComponent(p.project)}?card=secrets&item=${encodeURIComponent(idOf(p.path, p.key)).replaceAll("%2F", "/")}`}>
              <code title={p.key}>{p.key}</code>
              <span>
                {p.project === project ? p.path.slice(1) : p.project_name}, {listed(p.envs.map(upper))}
              </span>
            </Link>
            <button type="button" className="sk-button" title="One new value wherever it is" onClick={() => go({ everywhere: p.key, item: null, add: null, folder: null, ask: null })}>
              Replace
            </button>
          </div>
        ))}
        {(rows.size > 20 || found.value.truncated) && <p className="sk-note">There are more. Type more of the name.</p>}
      </section>
    </>
  );
}
