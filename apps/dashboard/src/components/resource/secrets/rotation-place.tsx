import { useDeferredValue, useState } from "react";
import { confirmAction } from "@/components/confirm-dialog";
import { useKnown } from "@/lib/known";
import { noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import type { Link, Rotation } from "@/lib/secrets-api";
import { agoMs } from "@/lib/time";
import { usePageAddress } from "../address";
import { Outline } from "../outline";
import { AskAdmins } from "../people";
import { Amount, Choice, Pick as Choose } from "../settings";
import { Chips, Fact, Unread } from "../values";
import { useCame, type Came } from "./came";
import { idOf, pathOf, read, useApi, versionOf, type Project, type Secret } from "./data";
import { Empty } from "./empty";
import { Firsts } from "./line";
import { Row } from "./machines";
import { Exact } from "./raw";
import { plainly, thing } from "./reason";
import type { Room } from "./several";
import { DAY_NAMES, graces, onYourClock, overlap, planned, readWindow, sayEvery, sayLong, sayOverlap, sayWindow, windowWrong, type Plan, type Window } from "./rotation";
import { Find } from "./syncs-place";
import { wordFor } from "./where";
import { listed, upper, when } from "./words";
import { useWho } from "./who";
import { useWrite } from "./write";

/** A certificate's key is renewed with it, by a plan of its own. */
const byItself = (r: Rotation) => r.kind === "public_cert";
const idFor = (r: Rotation) => `${r.environment} ${r.path} ${r.keys.join()}`;
const planOf = (r: Rotation): Plan => ({ days: r.rotate_days, window: readWindow(r.rotate_window), grace: r.grace_minutes });

/** The names one credential is under. Moved ones can be in another folder than the first. */
function heldBy(r: Rotation, secrets: readonly Secret[]) {
  const has = (s: Secret) => {
    const c = s.cells[r.environment];
    return c?.source === "own" && c.link?.mode === "managed" && c.link.kind === r.kind && c.link.ref === r.ref;
  };
  const out: Secret[] = [];
  for (const key of r.keys) {
    // The same name in two folders is in the list twice.
    const all = secrets.filter((s) => s.key === key && has(s) && !out.includes(s));
    const one = all.find((s) => s.path === r.path) ?? all[0];
    if (one) out.push(one);
  }
  return out;
}

/** They're told apart by their folder only when they aren't all in one. */
const calledIn = (held: readonly Secret[]) => (s: { key: string; path?: string }) => (s.path && s.path !== "/" && held.some((o) => o.path !== s.path) ? `${s.path.slice(1)}/${s.key}` : s.key);
const namesOf = (r: Rotation, held: readonly Secret[]) => (held.length === r.keys.length ? held.map(calledIn(held)) : r.keys);

/** Every key roll makes itself: when the next one is made, and what went wrong with the last. */
export function Rotations({ of, project, can }: Room) {
  const { asked, go } = usePageAddress();
  const path = `${pathOf(project.id)}/rotations`;
  const heard = useKnown<Rotation[]>(path, { every: 30_000, read: () => read(path) });
  const came = useCame(project.id, of.secrets);
  const [query, setQuery] = useState("");
  const typed = useDeferredValue(query).toLowerCase();
  // Where one stood when it was first seen: one that's put right doesn't jump away from under the hand.
  const [stood] = useState(() => new Map<string, number>());
  if (!heard.value) return heard.error ? <div className="sk-log sk-let"><Unread what="what's rotated" error={heard.error} again={heard.again} /></div> : <Outline />;
  const nameOf = (slug: string) => of.envs.find((e) => e.slug === slug)?.name ?? slug;
  const rank = (r: Rotation) => {
    const id = idFor(r);
    if (!stood.has(id)) stood.set(id, r.last_error ? 0 : 1);
    return stood.get(id)!;
  };
  const list = heard.value
    .filter((r) => typed.split(/\s+/).every((q) => `${r.keys.join(" ")} ${r.name} ${nameOf(r.environment)}`.toLowerCase().includes(q)))
    .sort((a, b) => rank(a) - rank(b) || (a.next_due ?? 0) - (b.next_due ?? 0) || a.keys[0].localeCompare(b.keys[0]));
  const groups = [
    ["On a schedule", list.filter((r) => r.rotate_days || byItself(r))],
    ["Only by hand", list.filter((r) => !r.rotate_days && !byItself(r))],
  ] as const;
  const opened = list.find((r) => (!asked.env || r.environment === asked.env) && (r.keys.some((k) => asked.item === idOf(r.path, k)) || heldBy(r, of.secrets).some((s) => s.id === asked.item)));
  return (
    <div className="sk-log sk-let sk-syncs">
      {heard.value.length > 6 && (
        <Firsts>
          <Find value={query} set={setQuery} label="Find what's rotated" />
        </Firsts>
      )}
      {!heard.value.length && (
        <Empty says="Nothing is rotated yet" more="roll can replace what it makes itself on a schedule: a database's login, a service's key.">
          {can.manage && (
            <button className="sk-button sk-outline" onClick={() => go({ place: "sources", item: "new" })}>
              Add a source
            </button>
          )}
        </Empty>
      )}
      {groups.map(
        ([title, rows]) =>
          rows.length > 0 && (
            <section key={title}>
              <h2>{title}</h2>
              {rows.map((r) => (
                <Row
                  key={idFor(r)}
                  open={opened === r}
                  toggle={() => go(opened === r ? { item: null, env: null } : { item: idOf(r.path, r.keys[0]), env: r.environment }, true)}
                  mark={came.mark(r, 20)}
                  name={listed(namesOf(r, heldBy(r, of.secrets)))}
                  says={r.last_error ? "couldn't be rotated" : undefined}
                  bad
                  small={r.last_error && r.failed_at ? agoMs(r.failed_at) : [r.name, r.rotate_days && sayEvery(r.rotate_days)].filter(Boolean).join(", ")}
                  where={nameOf(r.environment)}
                  last={byItself(r) ? "With its certificate" : !r.next_due ? (r.issued_at ? `Made ${when(r.issued_at)}` : "") : r.next_due <= Date.now() ? "Due now" : `Next ${when(r.next_due)}`}
                >
                  <Opened room={{ of, project, can }} r={r} came={came} again={heard.again} />
                </Row>
              ))}
            </section>
          ),
      )}
      {typed && heard.value.length > 0 && !list.length && <p className="sk-none">Nothing by that name</p>}
    </div>
  );
}

function Opened({ room, r, came, again }: { room: Room; r: Rotation; came: Came; again: () => Promise<void> }) {
  const { project, can } = room;
  // Undo comes long after the save, and changes when it's next too.
  const of: Project = { ...room.of, changed: () => (room.of.changed(), void again()) };
  const { go } = usePageAddress();
  const api = useApi(project.id);
  const { write, busy, nameOf } = useWrite(project.id, of);
  const [turning, setTurning] = useState(false);
  const who = useWho();
  const where = nameOf(r.environment);
  const held = heldBy(r, of.secrets);
  const names = listed(namesOf(r, held));
  const from = came.source(r);
  const works = overlap({ mode: "managed", options: { grace_minutes: r.grace_minutes } }, from);
  const yes = !!of.envs.find((e) => e.slug === r.environment)?.approvals;
  /** Another plan, or a new link, that somebody asked for already. */
  const waitsAs = (said: string) => of.asks.value?.find((a) => a.env === r.environment && a.change?.state === "open" && a.change.message.startsWith(said) && a.change.items.some((i) => i.path === r.path && r.keys.includes(i.key)));
  const planWaits = waitsAs("changed when");
  const linkWaits = waitsAs("linked ");
  const waits = linkWaits ?? planWaits;
  const its = r.keys.length > 1 ? "them" : "it";
  const about = { who, what: thing(r, came) };
  const why = plainly(r.last_error ?? "", about);

  // In a protected environment its name is typed.
  const word = wordFor(of.envs.filter((e) => e.slug === r.environment), r.keys.length === 1 ? names : undefined);
  const rotate = async () => {
    if (!(await confirmAction(`Rotate ${names} in ${where}? roll makes a new one now. ${sayOverlap(works)}.`, { action: "Rotate", danger: false, word }))) return;
    setTurning(true);
    try {
      await toDo(`Rotate ${names} in ${where}`, () => api.rotate(r.environment, r.keys[0], r.path));
      showNotice({ text: `${names} ${r.keys.length > 1 ? "were" : "was"} rotated in ${where}${works ? `. ${sayOverlap(works)}` : ""}` });
    } catch (e) {
      noticeFailed(`Couldn't rotate ${names}`, e);
    }
    room.of.changed();
    await again();
    setTurning(false);
  };
  const save = async (plan: Plan) => {
    if (!works && !yes && !(await confirmAction(`Save this and rotate ${names} in ${where}? roll makes a new one now. ${sayOverlap(works)}.`, { action: "Save and rotate", danger: false, word }))) return false;
    const ops = held.map((s) => {
      const cell = s.cells[r.environment]!;
      return { op: "set" as const, key: s.key, path: s.path, link: planned(cell.link as Link, plan), if_version: versionOf(cell) };
    });
    const done = await write([{ env: r.environment, path: r.path, ops }], {
      done: `${names} ${r.keys.length > 1 ? "are" : "is"} rotated ${plan.days ? sayEvery(plan.days) : "only by hand"} now`,
      failed: `Couldn't change when ${names} ${r.keys.length > 1 ? "are" : "is"} rotated in ${where}`,
      message: `changed when ${names} ${r.keys.length > 1 ? "are" : "is"} rotated`,
    });
    return !!done;
  };
  return (
    <>
      {r.last_error && (
        <div className="sk-stopped">
          <p>
            {why && `${why.says} `}
            {r.issued_at ? `You still have the one from ${when(r.issued_at)}.` : "You still have the one before."}
            {r.rotate_days && !why?.link ? " roll keeps trying by itself." : ""}
          </p>
          <Exact of={r.last_error} about={about} />
        </div>
      )}
      {waits && (
        <p className="sk-stopped">
          {linkWaits ? "The new link" : "A new schedule"} is waiting for approval.{" "}
          <button className="sk-link" onClick={() => go({ place: "approvals", item: null, env: null, ask: `${waits.env}:${waits.id}` })}>
            Look at it
          </button>
        </p>
      )}
      {can.manage && !byItself(r) && held.length === r.keys.length ? (
        <Planning key={JSON.stringify(planOf(r))} r={r} works={works} yes={yes} vendor={from?.raw.vendor} busy={busy} save={save} />
      ) : (
        <div className="sk-facts">
          <Fact name={`roll replaces ${its}`}>
            <b>{byItself(r) ? "With the certificate" : r.rotate_days ? upper(sayEvery(r.rotate_days)) : "Only by hand"}</b>
          </Fact>
          {r.rotate_window && (
            <Fact name="At">
              <b>{sayWindow(readWindow(r.rotate_window)!)}</b>
            </Fact>
          )}
          {!byItself(r) && (
            <Fact name="The old one works">
              <b>{works ? `${sayLong(works)} longer` : "No longer"}</b>
            </Fact>
          )}
        </div>
      )}
      <div className="sk-facts">
        <Fact name={r.keys.length > 1 ? "Secrets" : "Secret"}>
          <b className="sk-gives">
            {(held.length ? held : r.keys.map((key) => ({ id: idOf(r.path, key), key }))).map((s) => (
              <button key={s.id} className="sk-link" onClick={() => go({ place: null, item: s.id, env: r.environment })}>
                <code>{calledIn(held)(s)}</code>
              </button>
            ))}
          </b>
        </Fact>
        <Fact name="Comes from">
          <b className="sk-gives">
            {came.leads(r) ? (
              <button className="sk-link" onClick={() => go({ ...came.leads(r)!, env: null })}>
                {came.name(r)}
              </button>
            ) : (
              r.name
            )}
          </b>
        </Fact>
        {r.issued_at && (
          <Fact name="Last made">
            <b>{when(r.issued_at)}</b>
          </Fact>
        )}
      </div>
      {why?.link ? null : can.in({ name: r.environment }).change ? (
        <div className="sk-actions">
          <button className="sk-button sk-outline" disabled={turning || busy} onClick={() => void rotate()}>
            {turning ? "Rotating…" : r.last_error ? "Try again" : "Rotate now"}
          </button>
        </div>
      ) : (
        r.last_error && (
          <p className="sk-note">
            Somebody who may change {its} can try again. <AskAdmins environment={{ name: r.environment }} />
          </p>
        )
      )}
    </>
  );
}

const OTHER = -1;
const usual = [7, 30, 60, 90, 180, 365];
const night: Window = { days: [6], from: "02:00", to: "04:00" };
/** When a new one is made. A plan is part of what the key is made with, so another plan makes another key. */
function Planning({ r, works, yes, vendor, busy, save }: { r: Rotation; works: number; /** It takes somebody else's, first. */ yes: boolean; vendor?: unknown; busy: boolean; save: (p: Plan) => Promise<boolean> }) {
  const was = planOf(r);
  const [plan, set] = useState(was);
  const [own, setOwn] = useState(!!was.days && !usual.includes(was.days));
  const [tried, setTried] = useState(false);
  const change = (p: Partial<Plan>) => set((o) => ({ ...o, ...p }));
  const { days, window, grace } = plan;
  const touched = JSON.stringify(plan) !== JSON.stringify(was);
  const wrong = (own && !(days && days <= 3650 && Number.isInteger(days)) && "A number of days, 3650 at most") || (days && window && windowWrong(window)) || undefined;
  const clock = window && onYourClock(window);
  const reset = () => (set(was), setOwn(!!was.days && !usual.includes(was.days)), setTried(false));
  return (
    <form
      className="sk-letting sk-plan"
      onSubmit={(e) => {
        e.preventDefault();
        setTried(true);
        if (!wrong && !busy) void save(plan).then((done) => done && reset());
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape" || !touched) return;
        e.preventDefault();
        e.stopPropagation();
        reset();
      }}
    >
      <div className="sk-asks-for">
        <span>Rotate</span>
        <div className="sk-choose">
          <Choose label="How often" value={own ? OTHER : (days ?? 0)} options={[[0, "Only by hand"], ...usual.map((d) => [d, upper(sayEvery(d))] as const), [OTHER, "Other"]]} onChange={(d) => (setOwn(d === OTHER), change({ days: d === OTHER ? (days ?? 45) : d || null }))} />
          {own && <Amount label="Days" unit="days" none="Days" value={days} onChange={(n) => change({ days: n })} />}
        </div>
      </div>
      {(days || own) && (
        <div className="sk-asks-for sk-hours">
          <span>When</span>
          <Choice label="When" value={window ? "at" : "any"} options={[["any", "Any time"], ["at", "Only at set times"]]} onChange={(v) => change({ window: v === "at" ? (was.window ?? night) : null })} />
          {window && (
            <div className="sk-first-col">
              <Chips label="Days" of={DAY_NAMES.map((name, i) => ({ slug: String(i), name }))} on={window.days.map(String)} set={(d) => change({ window: { ...window, days: d.map(Number) } })} />
              <div>
                <input type="time" aria-label="From" value={window.from} onChange={(e) => change({ window: { ...window, from: e.target.value } })} />
                to
                <input type="time" aria-label="To" value={window.to} onChange={(e) => change({ window: { ...window, to: e.target.value } })} />
                UTC
              </div>
              {clock && <small>{clock}</small>}
            </div>
          )}
        </div>
      )}
      <div className="sk-asks-for">
        <span>The old one works</span>
        {works || r.grace_minutes === 0 ? <Choose label="How long the old one still works" value={grace} options={[...new Set([...graces(r.kind, vendor), was.grace])].sort((a, b) => a - b).map((m) => [m, m ? `${sayLong(m)} longer` : "Not any more"] as const)} onChange={(g) => change({ grace: g })} /> : <span>Not any more. There's room for one only</span>}
      </div>
      {touched && (
        <div className="sk-letting-end">
          <button className="ls-button" disabled={busy}>
            {busy ? "Saving…" : yes ? "Ask to change it" : "Save and rotate now"}
          </button>
          <button type="button" className="ls-button" data-quiet onClick={reset}>
            Cancel
          </button>
          <p className="sk-note" data-bad={(tried && wrong) || undefined} role={tried && wrong ? "alert" : undefined}>
            {tried && wrong ? wrong : `${yes ? "Somebody else has to approve it. Then a new key is made" : "Changing the schedule makes a new key now"}. ${sayOverlap(works)}`}
          </p>
        </div>
      )}
    </form>
  );
}
