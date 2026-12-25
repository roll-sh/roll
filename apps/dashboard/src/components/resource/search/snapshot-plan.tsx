import { useState, type FormEvent } from "react";
import { SquareTerminal, Trash2 } from "lucide-react";
import { Switch } from "@/components/agents/ui/switch";
import { confirmAction } from "@/components/confirm-dialog";
import { formatCount } from "@/lib/format-count";
import { esJson } from "@/lib/search-api";
import type { SlmRow, SmRow } from "@/lib/search-snapshots";
import { usePageAddress } from "../address";
import { inWords } from "../nosql/data";
import { Folded, Pick } from "../settings";
import { Button } from "../states";
import { ChangeHere } from "./change-here";
import { intoView, useSearch, why } from "./data";
import { Into, Line, Which } from "./snapshot-new";
import { called, DAYS, holds, keepSays, keepsLess, noBucket, outlived, patterns, planStands, planWrong, reachSays, slmBody, smBody, usual, whenSays, type Plan, type Typed, type When } from "./snapshots";
import { forget, useTyped } from "./typed";
import { CopyList, heldIn, type Snaps } from "./snapshots-place";

const enc = encodeURIComponent;
const of = (id: string, os: boolean) => (os ? `/_plugins/_sm/policies/${enc(id)}` : `/_slm/policy/${enc(id)}`);
const EVERY: readonly (readonly [When["every"], string])[] = [
  ["day", "Every day"],
  ["week", "Every week"],
  ["hour", "Every hour"],
  ["own", "On a schedule of its own"],
];
const AGES: readonly (readonly [string, string])[] = [
  ["7d", "7 days"],
  ["14d", "14 days"],
  ["30d", "30 days"],
  ["90d", "90 days"],
  ["365d", "A year"],
  ["", "For good"],
];

/** The copies a schedule took. */
const tookBy = (all: Snaps, p: Plan, os: boolean) =>
  all.places
    .flatMap((x) => heldIn(all, x.name))
    .filter((s) => s.policy === p.id || (os && s.repository === p.into && s.name.startsWith(`${p.id}-`)));

/** Keeping less deletes copies that are there: says how many, where they could be read. */
async function mayKeepLess(all: Snaps, was: Plan, next: Typed, os: boolean): Promise<boolean> {
  if (!keepsLess(was.keeps, next.keeps)) return true;
  const read = Array.isArray(all.copies[was.into]);
  const n = outlived(tookBy(all, was, os), next.keeps, os ? 1 : 0, Date.now());
  const goes = !read
    ? "Snapshots it took before that are past this are deleted the next time it tidies up."
    : n
      ? `${formatCount(n)} of the snapshots it took ${n === 1 ? "is" : "are"} deleted the next time it tidies up.`
      : "None of the snapshots it took goes right away, but they go sooner than before.";
  const says = keepSays(next.keeps);
  return confirmAction(`Keep fewer snapshots of ${was.id}? ${says}. ${goes} A deleted snapshot can't be brought back.`, { action: "Keep fewer", danger: true });
}

function useSave(os: boolean) {
  const { cluster: c } = useSearch();
  return (t: Typed, was?: Plan) => {
    if (!os) return esJson(c.id, "PUT", of(t.id, false), slmBody(t, (was?.raw as SlmRow | undefined)?.info.policy));
    const doc = (was?.raw as SmRow | undefined)?.doc;
    // A change says which one it was made from, so nobody's is lost.
    return esJson(c.id, doc ? "PUT" : "POST", of(t.id, true) + (doc ? `?if_seq_no=${doc._seq_no}&if_primary_term=${doc._primary_term}` : ""), smBody(t, doc?.sm_policy));
  };
}

export function NewPlan({ of: all, made }: { of: Snaps; made: (id: string) => void }) {
  return (
    <div className="se-feed">
      <div>
        <h2>New schedule</h2>
        <Form of={all} done={made} />
      </div>
    </div>
  );
}

function Form({ of: all, was, done, close }: { of: Snaps; was?: Plan; done: (id: string) => void; close?: () => void }) {
  const { cluster: c } = useSearch();
  const os = c.flavor === "opensearch";
  const save = useSave(os);
  const fresh = was ? undefined : "schedule";
  const [t, set] = useTyped<Typed>(c.id, fresh, "all", () => was ?? { id: "", into: usual(all.places), indexes: [], when: { every: "day", at: "02:00", day: 0, cron: os ? "0 2 * * *" : "0 0 2 * * ?" }, zone: "UTC", keeps: os ? { age: "", least: "", most: "14" } : { age: "30d", least: "5", most: "50" }, global: true });
  const [which, take] = useTyped(c.id, fresh, "of", () => t.indexes.join(", "));
  // What was typed before may name a bucket that's gone since, or only read.
  const into = was ? t.into : usual(all.places, t.into);
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const when = (more: Partial<When>) => set({ ...t, when: { ...t.when, ...more } });
  const keeps = (more: Partial<Typed["keeps"]>) => set({ ...t, keeps: { ...t.keeps, ...more } });
  const { every, at, day, cron } = t.when;
  const local = t.zone === "UTC" && new Date(`2026-01-01T${at}:00Z`).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", hourCycle: "h23" });
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (busy) return;
    const next = { ...t, into, id: t.id.trim(), indexes: patterns(which) };
    const no = planWrong(next, was ? [] : all.plans.map((p) => p.id), !os);
    if (no) return say(no);
    if (was && !(await mayKeepLess(all, was, next, os))) return;
    work(true);
    say("");
    try {
      await save(next, was);
      await all.again();
      if (fresh) forget(c.id, fresh);
      done(next.id);
    } catch (e) {
      say(why(e));
      work(false);
    }
  };
  return (
    <form className="se-apps se-model" onSubmit={submit} onInput={() => say("")}>
      {!was && (
        <label>
          Name
          <input className="ls-text" value={t.id} placeholder="nightly" autoFocus spellCheck={false} autoCapitalize="none" autoComplete="off" onChange={(e) => set({ ...t, id: e.target.value.toLowerCase().replace(/\s+/g, "-") })} />
        </label>
      )}
      <Line name="Takes one">
        {every === "week" && <Pick label="Day" value={day} options={DAYS.map((d, i) => [i, d] as const)} onChange={(day) => when({ day })} />}
        {(every === "day" || every === "week") && <input type="time" className="ls-text se-time" aria-label={`Time, ${t.zone}`} required value={at} onChange={(e) => e.target.value && when({ at: e.target.value })} />}
        <Pick label="How often" value={every} options={EVERY} onChange={(every) => when({ every })} />
      </Line>
      {(every === "day" || every === "week") && <p>{`The time is in ${t.zone}.${local && local !== at ? ` ${at} is ${local} where you are.` : ""}`}</p>}
      {every === "own" && (
        <label>
          <span>
            Its schedule<small>{os ? " minute, hour, day, month, weekday" : " second, minute, hour, day, month, weekday, or a length of time such as 30m"}</small>
          </span>
          <input className="ls-text" value={cron} spellCheck={false} autoCapitalize="none" autoComplete="off" onChange={(e) => when({ cron: e.target.value })} />
        </label>
      )}
      <Into of={all} value={into} set={(into) => set({ ...t, into })} />
      <Which value={which} set={take} later />
      <Line name="Each is kept">
        <Pick label="Each is kept" value={t.keeps.age} options={[...(AGES.some(([a]) => a === t.keeps.age) ? [] : [[t.keeps.age, t.keeps.age] as const]), ...AGES.map(([a, says]) => [a, !a && t.keeps.most ? `However old, the last ${t.keeps.most}` : says] as const)]} onChange={(age) => keeps({ age })} />
      </Line>
      {t.keeps.age && (t.keeps.most || Number(t.keeps.least) > 1) && <p>{keepSays(t.keeps)}. The numbers are under More.</p>}
      <Folded title="More">
        <label>
          <span>
            Always keep the last<small> however old they are</small>
          </span>
          <input className="ls-text se-count" inputMode="numeric" value={t.keeps.least} placeholder="1" onChange={(e) => keeps({ least: e.target.value.replace(/\D/g, "") })} />
        </label>
        <label>
          <span>
            Never keep more than<small> empty means as many as there are</small>
          </span>
          <input className="ls-text se-count" inputMode="numeric" value={t.keeps.most} placeholder="50" onChange={(e) => keeps({ most: e.target.value.replace(/\D/g, "") })} />
        </label>
        <label className="se-switch">
          <span>Templates, pipelines and settings too</span>
          <Switch size="sm" checked={t.global} onCheckedChange={(global) => set({ ...t, global })} />
        </label>
      </Folded>
      <p>A sleeping cluster is woken for it, and sleeps again afterwards.</p>
      {wrong && <p role="alert">{wrong}</p>}
      <div>
        <Button type="submit" data-main disabled={busy}>
          {busy ? "Saving" : was ? "Save" : "Make it"}
        </Button>
        {close && (
          <Button disabled={busy} onClick={close}>
            Cancel
          </Button>
        )}
      </div>
    </form>
  );
}

/** One schedule: how it's doing, what it took, and changing it. */
export function OnePlan({ plan: p, of: all, gone }: { plan: Plan; of: Snaps; gone: () => void }) {
  const { cluster: c, write, parentOf } = useSearch();
  const { go } = usePageAddress();
  const os = c.flavor === "opensearch";
  const save = useSave(os);
  const [busy, work] = useState("");
  const [wrong, say] = useState("");
  const [editing, edit] = useState<boolean>();
  const [term, find] = useState("");
  const place = all.places.find((x) => x.name === p.into);
  const is = planStands(p, place, all.stopped);
  const can = !!place && !place.reads;
  const path = of(p.id, os);
  const copies = tookBy(all, p, os);
  const run = async (what: string, act: () => Promise<unknown>) => {
    work(what);
    say("");
    try {
      await act();
      await all.again();
    } catch (e) {
      say(why(e));
    }
    work("");
  };
  const remove = async () => {
    if (!(await confirmAction(`Delete ${p.id}? It takes no more snapshots, and those it took stay until somebody deletes them.`, { action: "Delete", danger: true }))) return;
    await run("delete", async () => (await esJson(c.id, "DELETE", path), gone()));
  };
  const soon = can && p.next && !p.off && !all.stopped ? Math.max(60, (p.next - Date.now()) / 1000) : 0;
  return (
    <div className="se-feed">
      <div>
        <header>
          <div>
            <h2>{p.id}</h2>
            <p role="status" data-bad={is.bad} data-busy={is.busy}>
              {is.says}
              {soon > 0 && !p.busy && p.last && `, next in ${inWords(soon, 1)}`}
            </p>
          </div>
          <div>
            {p.inherited ? (
              <Button data-main disabled={!!busy} onClick={() => void run("own", () => save(p, p))}>
                Run it here too
              </Button>
            ) : os ? (
              <Button data-main={p.off || undefined} disabled={!!busy} onClick={() => void run("pause", () => esJson(c.id, "POST", `${path}/${p.off ? "_start" : "_stop"}`))}>
                {p.off ? "Go on" : "Pause"}
              </Button>
            ) : (
              <Button disabled={!!busy || p.busy || !can} onClick={() => void run("now", () => esJson(c.id, "PUT", `${path}/_execute`))}>
                {busy === "now" ? "Starting" : "Take one now"}
              </Button>
            )}
          </div>
        </header>
        {p.inherited && <p>It came with the branch, and the branch leaves it to its parent. Nothing is taken or deleted here.</p>}
        {!place && !p.inherited ? (
          <p role="alert">{`There's no bucket called ${p.into} here any more. Choose another place under Change it, or add the bucket again under the same name.`}</p>
        ) : place?.reads && !p.inherited ? (
          <p role="alert">{`${parentOf(c) ? `A branch doesn't write to its parent's bucket, so it can't save snapshots in ${called(place)}` : `${called(place)} is only read here, so no snapshot can be saved in it`}. ${all.places.some((x) => !x.reads) ? "Choose another place under Change it." : "Add a bucket to save them in, and choose it under Change it."}`}</p>
        ) : (
          p.last?.wrong && <p role="alert">{noBucket(p.last.wrong, place ? holds(place) : p.into)}</p>
        )}
        {wrong && (
          <p role="alert" ref={intoView}>
            {wrong}
          </p>
        )}
        {editing ? (
          <ChangeHere close={() => edit(false)}>
            <Form of={all} was={p} done={() => edit(false)} close={() => edit(false)} />
          </ChangeHere>
        ) : (
          <dl>
            <div>
              <dt>Takes one</dt>
              <dd>{whenSays(p.when, p.zone)}</dd>
            </div>
            <div>
              <dt>Kept in</dt>
              <dd>
                {place ? (
                  <button className="ns-follow" onClick={() => go({ schedule: null, bucket: p.into })}>
                    {called(place)}
                  </button>
                ) : (
                  <span data-bad>{`${p.into}, which isn't here any more`}</span>
                )}
              </dd>
            </div>
            <div>
              <dt>Of</dt>
              <dd>{reachSays(p.indexes)}</dd>
            </div>
            <div>
              <dt>For how long</dt>
              <dd>{keepSays(p.keeps)}</dd>
            </div>
          </dl>
        )}
        <section className="se-models se-snaps">
          <h3>What it took</h3>
          <CopyList copies={copies} term={term} find={find} none={place ? "Nothing yet." : `They're in ${p.into}.`} />
        </section>
        <footer>
          {!editing && <Button autoFocus={editing === false} onClick={() => edit(true)}>Change it</Button>}
          <Button onClick={() => write(`GET ${path}`)}>
            <SquareTerminal />
            Open in Console
          </Button>
          <Button disabled={!!busy} onClick={() => void remove()}>
            <Trash2 />
            Delete
          </Button>
        </footer>
      </div>
    </div>
  );
}
