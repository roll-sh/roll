import { useRef, useState } from "react";
import { Check, Copy, Ellipsis, Eraser, Eye, EyeOff, KeyRound, Pencil, Plus, RotateCw, Share2, ShieldCheck, Siren, Trash2, Undo2, User as Me } from "lucide-react";
import { Menu, MenuItem, MenuPopup, MenuSeparator, MenuSub, MenuSubPopup, MenuSubTrigger, MenuTrigger } from "@/components/agents/ui/menu";
import { confirmAction } from "@/components/confirm-dialog";
import { useLeaveGuard } from "@/lib/drafts";
import { useKnown } from "@/lib/known";
import { copyOrSay, noticeFailed, showNotice } from "@/lib/notice";
import { toDo } from "@/lib/reauth";
import { canRotate, SecretsError, secretsWhoami, type DismissReason, type Environment, type Finding, type Required, type WhoAmI } from "@/lib/secrets-api";
import { rollRef } from "@/lib/secrets-ref";
import { misfit } from "@/lib/secrets-required";
import type { PageProps } from "../page";
import { AskAdmins } from "../people";
import { useCopied } from "../top-row";
import { usePageAddress } from "../address";
import { Chips, CopyValue, Panel, ShownValue, Typed, Unread, useShown, type OneShown } from "../values";
import { Details } from "./about";
import { useLeft } from "./everywhere";
import { sayWaits, useWaitsFor } from "./approvers";
import { askId, forYou, waiting } from "./asks";
import { itsOwn, useCame } from "./came";
import { overlap, sayEvery, sayOverlap } from "./rotation";
import { folderOf, idOf, linkOf, useApi, useDetails, useHistory, useRequired, values, versionOf, type Ask, type Past, type Project, type Run, type Secret } from "./data";
import { OneTime } from "./one-time";
import { Reaches, Working } from "./reach";
import { Share } from "./share";
import { Takes, Why } from "./takes";
import { sayReads, useReads } from "./reads";
import { TakesIn } from "./refs";
import { readers, useServices, type User } from "./used";
import { UsedBy } from "./used-by";
import { useWho } from "./who";
import { useAbout } from "./raw";
import { either, hasMoved, listed, many, places, saying, troubles, upper, when } from "./words";
import { askWhere } from "./where";
import { useWrite } from "./write";

export type Room = { of: Project; project: PageProps["project"]; can: PageProps["can"]; s: Secret; rule?: Required; /** Environments whose value nobody may see, whatever their role. */ never: readonly string[] };

function Value({ room, run, takes, one, editing, edit, services }: { room: Room; run: Run; /** The names of others its value has in it. */ takes: readonly string[]; one: OneShown; editing?: string; edit: (env?: string) => void; services: readonly User[] }) {
  const { of, project, can, s, rule } = room;
  const api = useApi(project.id);
  const came = useCame(project.id, of.secrets);
  const { asked, go } = usePageAddress();
  const { write, busy } = useWrite(project.id, of);
  const waitsFor = useWaitsFor(project.id, of);
  const { cell, envs } = run;
  const slugs = envs.map((e) => e.slug);
  const key = slugs[0];
  const shown = one.now?.at === key;
  const where = places(envs, of.envs.length);
  const open = !!editing && slugs.includes(editing);
  const [draft, setDraft] = useState("");
  const [into, setInto] = useState<string[]>();
  const [asking, setAsking] = useState(false);
  const [why, setWhy] = useState("");
  /** It takes somebody's yes to see it here: who says yes reads why. */
  const [wish, setWish] = useState(false);
  const mine = envs.filter((e) => of.may(e.slug));
  // Several have the same one: only the one that's open changes, unless the others are chosen too.
  const chosen = into ?? mine.map((e) => e.slug).filter((e) => e === editing);
  const again = useRef<HTMLButtonElement>(null);
  const called = of.reads ? where : upper(where);
  const bad = draft ? misfit(rule, draft) : null;
  useLeaveGuard(!!draft);
  const totp = rule?.type === "totp" && !!cell;
  const dynamic = cell?.link?.mode === "dynamic";
  const never = slugs.some((e) => room.never.includes(e));
  const seen = of.opens(key) && !never;
  const donor = cell ? undefined : of.envs.findLast((e) => of.opens(e.slug) && !e.reveal_approval && s.cells[e.slug] && !s.cells[e.slug]!.link && !s.cells[e.slug]!.personal);
  const load = (what = "Show") => toDo(`${what} ${s.key} in ${where}`, () => api.value(envs.at(-1)!.slug, s.key, s.path));

  const stop = () => {
    setDraft("");
    setWhy("");
    setInto(undefined);
    edit(undefined);
    // The keyboard goes on from where it was.
    requestAnimationFrame(() => again.current?.focus({ preventScroll: true }));
  };
  const save = async () => {
    if (!draft || bad || !chosen.length || busy) return;
    const to = listed(chosen.map((slug) => of.envs.find((e) => e.slug === slug)!.name));
    // Linking is an admin's, taking the link out isn't.
    const last = !!cell?.link && !can.manage;
    if (last && !(await confirmAction(`Unlink ${s.key} in ${to}? It has your value then. Only an admin can link it to ${came.name(cell.link!)} again.`, { action: "Unlink it", danger: false }))) return;
    const ok = await write(
      chosen.map((env) => ({ env, path: s.path, ops: [{ op: "set", key: s.key, value: draft, ...(cell?.link && { link: null }), if_version: versionOf(s.cells[env]), ...(s.cells[env]?.personal && { type: "personal" as const }) }] })),
      { done: `Saved ${s.key} in ${to}`, failed: `Couldn't save ${s.key}`, message: why.trim() || `${cell?.link ? "unlinked" : cell ? "changed" : "added"} ${s.key}`, last },
    );
    // What was typed stays when it didn't work.
    if (ok) stop();
  };
  const reveal = () => {
    if (shown) return one.hide();
    setAsking(true);
    load().then(
      (v) => {
        one.show(key, v.value, v.problems[0]?.problem);
        // It was let in once, and that's used now.
        if (of.envs.find((e) => e.slug === envs.at(-1)!.slug)?.reveal_approval) of.changed();
      },
      (e) => {
        if (e instanceof SecretsError && e.code === "reveal_approval_required") setWish(true);
        else noticeFailed("Couldn't open it", e);
      },
    ).finally(() => setAsking(false));
  };
  const ask = async (reason: string) => {
    setAsking(true);
    try {
      await api.openRevealRequest(envs.at(-1)!.slug, { path: s.path, keys: [s.key], reason });
      showNotice({ text: "Asked. Once somebody says yes you can open it here, one time within an hour" });
      setWhy("");
      setWish(false);
      of.changed();
    } catch (e) {
      noticeFailed("Couldn't ask", e);
    }
    setAsking(false);
  };
  const same = async () => {
    const ok = await toDo(`Use ${donor!.name}'s ${s.key} in ${where}`, () => api.promote(key, donor!.slug, { path: s.path, keys: [s.key], message: `${s.key} as in ${donor!.name}` })).then(
      (r) => (showNotice({ text: r.request ? `${sayWaits(waitsFor({ env: key, change: r.request }))} in ${where}` : `${s.key} in ${where} is ${donor!.name}'s now` }), true),
      (e) => (noticeFailed(`Couldn't use ${donor!.name}'s`, e), false),
    );
    of.changed();
    if (ok) stop();
  };

  if (cell === undefined)
    return (
      <div className="sk-value">
        <div className="sk-value-row">
          <div>
            <strong>{called}</strong>
            <span className="sk-quiet">You can't look here</span>
          </div>
        </div>
      </div>
    );
  return (
    <div className="sk-value" data-open={open || undefined}>
      <div className="sk-value-row">
        <div>
          <strong>
            {called}
            {cell?.personal && <small>only yours</small>}
          </strong>
          {cell?.link ? (
            <span className="sk-from">
              {came.mark(cell.link)}
              {came.leads(cell.link) ? (
                <button className="sk-link" onClick={() => go(came.leads(cell.link!)!)}>
                  {came.name(cell.link)}
                </button>
              ) : (
                came.name(cell.link)
              )}
              {cell.link.mode === "managed" && (
                <button className="sk-link" title="When it's rotated" onClick={() => go({ place: "rotation", item: s.id, env: envs[0].slug })}>
                  <small>{[`its ${itsOwn(cell.link)}`, typeof cell.link.options?.rotate_days === "number" && sayEvery(cell.link.options.rotate_days)].filter(Boolean).join(", ")}</small>
                </button>
              )}
              {dynamic && <small>a new login each time</small>}
            </span>
          ) : cell ? (
            never ? (
              <span className="sk-quiet">Never shown. Only services get it</span>
            ) : (
              <span className="sk-dots" aria-label="Covered">
                ••••••••••••
              </span>
            )
          ) : (
            <span className="sk-quiet" data-bad={s.required || undefined}>
              {of.reads ? (
                <button className="sk-link" onClick={() => go({ env: of.reads!.slug })}>
                  {of.reads.name}'s
                </button>
              ) : s.required ? (
                "Missing"
              ) : (
                "Not set"
              )}
            </span>
          )}
          {cell?.misfit && <span className="sk-bad">{cell.misfit}</span>}
          {takes.length > 0 && <small className="sk-quiet sk-follows">Follows {listed(takes)}</small>}
          {cell?.source === "import" && <small className="sk-quiet">Kept in another folder. Change it there</small>}
        </div>
        {!open && (
          <>
            {cell && seen && (
              <>
                {dynamic && !shown ? (
                  <button className="sk-button sk-outline" disabled={asking} onClick={reveal}>
                    <KeyRound />
                    Get one
                  </button>
                ) : (
                  <button className="sk-button sk-icon" disabled={asking} title={shown ? "Hide" : "Show"} aria-label={`${shown ? "Hide" : "Show"} the value in ${where}`} onClick={reveal}>
                    {shown ? <EyeOff /> : <Eye />}
                  </button>
                )}
                {!dynamic && <CopyValue label={`Copy the value in ${where}`} load={() => load("Copy").then((v) => v.value)} />}
              </>
            )}
            {cell?.personal && (
              <button className="sk-button sk-icon" title="Use everybody's again" aria-label={`Use everybody's value in ${where} again`} disabled={busy} onClick={() => void write(slugs.map((env) => ({ env, path: s.path, ops: [{ op: "delete", key: s.key, type: "personal" }] })), { done: `You have everybody's ${s.key} again`, failed: `Couldn't go back to everybody's ${s.key}`, message: `removed an own value of ${s.key}` })}>
                <Undo2 />
              </button>
            )}
            {mine.length > 0 && cell?.source !== "import" && (
              <button ref={again} className={cell ? "sk-button sk-icon" : "sk-button sk-outline"} title={cell?.link ? "Type a value instead" : cell ? "Change" : undefined} aria-label={(cell?.link ? "Type a value instead in " : cell ? "Change the value in " : "Add a value in ") + where} onClick={() => edit((mine.find((e) => e.slug === asked.env) ?? mine[0]).slug)}>
                {cell ? <Pencil /> : <Plus />}
                {!cell && "Add"}
              </button>
            )}
          </>
        )}
      </div>
      {totp && cell && !open && (
        <OneTime
          where={where}
          load={seen ? () => toDo(`Show ${s.key}'s code in ${where}`, () => api.totp(key, s.key, s.path)) : undefined}
          check={of.may(key) && cell.source !== "import" ? (code) => toDo(`Check a code for ${s.key} in ${where}`, () => api.verifyTotp(key, s.key, code, s.path)) : undefined}
        />
      )}
      <ShownValue of={one} at={key} says="Recorded in Activity" />
      {wish && !open && <Wish of={of} s={s} env={envs.at(-1)!} why={why} set={setWhy} busy={asking} ask={() => void ask(why.trim())} close={() => setWish(false)} />}
      {open && mine.length > 0 && (
        <form
          className="sk-change"
          onKeyDown={(e) => {
            if (e.key !== "Escape") return;
            e.preventDefault();
            e.stopPropagation();
            stop();
          }}
          onSubmit={(e) => {
            e.preventDefault();
            void save();
          }}
        >
          <TakesIn of={of} path={s.path} into={chosen} self={s.key} value={draft} set={setDraft}>
            <Typed auto value={draft} set={setDraft} label={"New value in " + where} placeholder="New value" bad={bad} enter={() => void save()} />
          </TakesIn>
          {cell?.link && (
            <p className="sk-note">
              It no longer comes from {came.name(cell.link)} then.{cell.link.mode === "managed" && ` ${sayOverlap(overlap(cell.link, came.source(cell.link)))}.`}
            </p>
          )}
          {mine.length > 1 && <Chips label="Where" of={mine} on={chosen} set={setInto} />}
          <Why envs={of.envs} into={chosen} value={why} set={setWhy} />
          <Takes services={services} envs={chosen} path={s.path} />
          <div className="sk-actions">
            {donor && (
              <button type="button" className="sk-button sk-start" disabled={busy} onClick={() => void same()}>
                Use {donor.name}'s
              </button>
            )}
            <button type="button" className="sk-button" onClick={stop}>
              Cancel
            </button>
            <button className="sk-button sk-primary" disabled={!draft || !!bad || !chosen.length || busy}>
              {busy ? "Saving…" : "Save"}
            </button>
          </div>
        </form>
      )}
    </div>
  );
}

const what = (p: Past) => (p.op === "delete" ? "Deleted" : p.what.includes("added") ? "Added" : p.what.includes("rotated") || (p.link?.mode === "managed" && p.what.includes("changed") && !p.what.includes("link")) ? "Rotated" : p.what.includes("link") ? (p.link ? "Linked" : "Unlinked") : p.what.includes("relinked") ? "Linked again" : p.what.includes("changed") ? "Changed" : p.what.includes("comment") ? "Note changed" : p.what.includes("tags") ? "Tags changed" : p.what.includes("expiry") ? "End changed" : p.what.some(hasMoved) ? "Moved" : "Changed");

const pastKey = (p: Past) => `${p.of[0].env}@${p.of[0].version}`;
function Line({ room, p, one }: { room: Room; p: Past; one: OneShown }) {
  const { of, project, can, s } = room;
  const api = useApi(project.id);
  const came = useCame(project.id, of.secrets);
  const who = useWho();
  const { write, busy, nameOf } = useWrite(project.id, of);
  const row = useRef<HTMLLIElement>(null);
  // Whoever says the last yes puts it in: who wrote it is in the request.
  const asked = of.asks.value?.find((a) => a.change?.applied_seq === p.seq && a.env === p.of[0].env)?.change;
  const yes = asked && [...new Set(asked.reviews.filter((r) => r.verdict === "approve").map((r) => who(r.person ?? r.by)))];
  const key = pastKey(p);
  const shown = one.now?.at === key;
  const where = places(p.envs.map((e) => ({ name: nameOf(e) })), of.envs.length);
  const value = () => toDo(`Open an older ${s.key} in ${where}`, () => api.versionValue(p.of[0].env, s.key, p.of[0].version, s.path)).then((v) => v.value);
  const seen = of.opens(p.of[0].env) && !room.never.includes(p.of[0].env);
  const opens = p.op === "set" && !p.purged && (!p.link || p.link.mode === "managed");
  /** Moving, tagging or noting something leaves versions with the value of now: nothing to bring back. */
  const same = !p.link && !!p.fp && p.of.every(({ env }) => s.cells[env]?.source === "own" && !s.cells[env]!.link && s.cells[env]!.fp === p.fp);
  /** Still linked like that: linking it again wouldn't bring the older one back. */
  const linked = !!p.link && p.of.every(({ env }) => s.cells[env]?.link && linkOf(s.cells[env]!.link!) === linkOf(p.link!));
  const restore = async () => {
    // A value alone is thrown away where a link gives it.
    const from = p.link ? undefined : p.of.map(({ env }) => s.cells[env]?.link).find(Boolean);
    const last = !!from && !can.manage;
    if (last && !(await confirmAction(`Unlink ${s.key} in ${where}? It has the older value then. Only an admin can link it to ${came.name(from)} again.`, { action: "Unlink it", danger: false }))) return;
    try {
      const old = p.link ? { link: p.link } : { value: await value(), ...(from && { link: null }) };
      await write(
        p.of.map(({ env }) => ({ env, path: s.path, ops: [{ op: "set", key: s.key, ...old, if_version: versionOf(s.cells[env]) }] })),
        { done: `${s.key} in ${where} is back to ${when(p.at)}`, failed: `Couldn't bring back ${s.key}`, message: `brought back ${s.key} from ${when(p.at)}`, last },
      );
      // Its button is gone now: the keyboard goes on from its row.
      row.current?.focus({ preventScroll: true });
    } catch (e) {
      noticeFailed("Couldn't bring it back", e);
    }
  };
  return (
    <li className="sk-past" ref={row} tabIndex={-1}>
      <div>
        <span>
          <b>{what(p)}</b> in {where}
          <small title={new Date(p.at).toLocaleString()}>
            {when(p.at)}
            {asked ? (
              <>
                <br />
                Written by {who(asked.author)}, {yes!.length ? `approved by ${listed(yes!)}` : `put in by ${who(p.by)} without approval`}
              </>
            ) : (
              `, ${who(p.by)}`
            )}
            {p.purged && ". The value was destroyed"}
          </small>
        </span>
        {seen && opens && (
          <button className="sk-button sk-icon" title={shown ? "Hide" : "Show"} aria-label={shown ? "Hide it" : `Show the value from ${when(p.at)}`} onClick={() => (shown ? one.hide() : void value().then((v) => one.show(key, v), (e) => noticeFailed("Couldn't open it", e)))}>
            {shown ? <EyeOff /> : <Eye />}
          </button>
        )}
        {p.now || same ? (
          <em>{p.now ? "Current" : "Same value"}</em>
        ) : (
          p.op === "set" &&
          !p.purged &&
          !linked &&
          (p.link ? can.manage : p.of.every((o) => of.may(o.env)) && seen) && (
            <button className="sk-button sk-outline" disabled={busy} onClick={() => void restore()}>
              Restore
            </button>
          )
        )}
      </div>
      <ShownValue of={one} at={key} says="Recorded in Activity" />
    </li>
  );
}

/** Asking to see a value where that takes somebody's yes. */
function Wish({ of, s, env, why, set, busy, ask, close }: { of: Project; s: Secret; env: Environment; why: string; set: (v: string) => void; busy: boolean; ask: () => void; close: () => void }) {
  const waits = of.asks.value?.some((a) => a.look?.yours && a.look.state === "open" && a.env === env.slug && a.look.path === s.path && a.look.keys?.includes(s.key));
  if (waits) return <p className="sk-note">You asked to see it. It opens here once somebody says yes.</p>;
  return (
    <form
      className="sk-box"
      onSubmit={(e) => {
        e.preventDefault();
        if (why.trim() && !busy) ask();
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        close();
      }}
    >
      <p>Somebody else has to let you see values in {env.name}.</p>
      <span className="sk-typed">
        <input autoFocus data-words aria-label="Why" value={why} maxLength={500} placeholder="Why you need it (they'll read this)" onChange={(e) => set(e.target.value)} />
      </span>
      <div className="sk-actions">
        <button type="button" className="sk-button" onClick={close}>
          Cancel
        </button>
        <button className="sk-button sk-primary" disabled={!why.trim() || busy}>
          Ask to see it
        </button>
      </div>
    </form>
  );
}

/** The last answer there was. */
function useLast<T>(value: T | undefined) {
  const last = useRef(value);
  if (value !== undefined) last.current = value;
  return last.current;
}
const none: readonly string[] = [];
const reasons = [
  ["revoked", "It doesn't work any more"],
  ["false_positive", "It's a false alarm"],
  ["used_in_tests", "It's only for tests"],
  ["wont_fix", "It can stay as it is"],
] as const satisfies readonly (readonly [DismissReason, string])[];

/** Where a value of one's own can stand in for everybody's. In a preview that's also one it reads from its environment. */
export const ownable = (of: Project, s: Secret) => of.mine.filter((e) => (s.cells[e.slug] ? !s.cells[e.slug]!.personal : !!of.reads));

/** A value only this person gets, over the one everybody has. */
function Mine({ room, close }: { room: Room; close: () => void }) {
  const { of, project, s, rule } = room;
  const { write, busy } = useWrite(project.id, of);
  const from = ownable(of, s);
  const [into, setInto] = useState<string[]>(from.slice(0, 1).map((e) => e.slug));
  const [draft, setDraft] = useState("");
  const bad = draft ? misfit(rule, draft) : null;
  useLeaveGuard(!!draft);
  const save = async () => {
    if (!draft || bad || !into.length || busy) return;
    if (await write(into.map((env) => ({ env, path: s.path, ops: [{ op: "set", key: s.key, value: draft, type: "personal", if_version: 0 }] })), { done: `Only you have this ${s.key}`, failed: `Couldn't save your own ${s.key}`, message: `own value of ${s.key}` })) close();
  };
  return (
    <form
      className="sk-box"
      aria-label="Your own value"
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
      onKeyDown={(e) => {
        if (e.key !== "Escape") return;
        e.preventDefault();
        e.stopPropagation();
        close();
      }}
    >
      <p>You get this one when you run things yourself. Everybody else, and every service, keeps the shared one.</p>
      <TakesIn of={of} path={s.path} into={into} self={s.key} value={draft} set={setDraft}>
        <Typed auto value={draft} set={setDraft} label="Your own value" placeholder="Your own value" bad={bad} enter={() => void save()} />
      </TakesIn>
      {from.length > 1 && <Chips label="Where" of={from} on={into} set={setInto} />}
      <div className="sk-actions">
        <button type="button" className="sk-button" onClick={close}>
          Cancel
        </button>
        <button className="sk-button sk-primary" disabled={!draft || !!bad || !into.length || busy}>
          {busy ? "Saving…" : "Save for me"}
        </button>
      </div>
    </form>
  );
}

/** One secret: its values one at a time, who starts with it, and what it was. */
export function One({ of: known, project, can, s, editing, edit, close }: Omit<Room, "rule" | "never"> & { editing?: string; edit: (env?: string) => void; close: () => void }) {
  const api = useApi(project.id);
  const rule = useRequired(project.id).value?.find((r) => r.key === s.key && r.path === s.path);
  // A change asks again by a new name: until that's heard, what was heard before it stays.
  const written = useDetails(project.id, s, known.envs);
  const details = useLast(written.value);
  const heard = useHistory(project.id, s, known);
  // What's shown here is heard again with the list: not everything about it makes a new version.
  const of: Project = { ...known, changed: () => (known.changed(), void written.again(), void heard.again(), void apps.again()) };
  const past = { error: heard.error, again: heard.again, value: useLast(heard.value) };
  const mayOwn = useKnown<WhoAmI>("/v1/secrets/whoami", { read: () => secretsWhoami() }).value?.personal === true;
  const apps = useServices(project);
  const services = apps.value ?? [];
  const { write, nameOf } = useWrite(project.id, of);
  const came = useCame(project.id, known.secrets);
  const one = useShown();
  const { asked, go } = usePageAddress();
  const [all, setAll] = useState(false);
  /** What "…" opened, over the values. */
  const [doing, setDoing] = useState<"share" | "mine">();
  const [copied, copy] = useCopied();

  const never = Object.entries(details ?? {}).flatMap(([env, d]) => (d.tags.includes("sensitive") ? [env] : []));
  const room: Room = { of, project, can, s, rule, never };
  const left = useLeft(project.id, s, known);
  const waitsFor = useWaitsFor(project.id, known);
  const says = (a: Ask) => {
    const it = `${a.yours ? "your" : `${named(a.by)}'s`} change in ${nameOf(a.env)}`;
    const how = a.change!.state === "approved" ? "is approved, but not applied yet" : a.change!.state === "rejected" ? "was turned down" : forYou(a) ? "waits for your yes" : undefined;
    const who = how ? undefined : waitsFor(a);
    return who && !who.length ? `Nobody else here can approve ${it}` : `${a.yours ? upper(it) : it} ${how ?? `waits for ${who ? either(who) : "approval"}`}`;
  };
  /** A change to it that isn't in yet. */
  const coming = (known.asks.value ?? []).filter((a) => a.change && waiting(a) && a.change.items.some((i) => i.key === s.key && i.path === s.path));
  const set = of.envs.filter((e) => s.cells[e.slug]);
  const covered = set.filter((e) => !of.opens(e.slug));
  /** Where it has to be set and isn't, and this person can't do it. */
  const lacking = s.required ? of.envs.filter((e) => s.cells[e.slug] === null && !of.may(e.slug)) : [];
  const list = values(s, of);
  const found = of.found.filter((f) => idOf(f.path, f.key) === s.id && !f.dismissed);
  const wrong = troubles(found).filter((t) => t.issue !== "missing" && t.first.level !== "warning");
  /** What they may say isn't a problem. */
  const fair = found.filter((f) => f.issue !== "missing" && of.may(f.environment));
  const about = Object.values(details ?? {});
  const note = about.find((d) => d.comment)?.comment || rule?.comment;
  const decoy = about.find((d) => d.decoy)?.decoy;
  const turns = set.filter((e) => of.may(e.slug) && s.cells[e.slug]!.link && canRotate(s.cells[e.slug]!.link!));
  const named = useWho();
  const aboutIt = useAbout(project.id, known);
  const reads = sayReads(useReads(project.id, s, set.map((e) => e.slug)) ?? [], { who: named, nameOf, added: past.value?.findLast((p) => p.what.includes("added"))?.at });
  const who = readers(services, s.path, set.map((e) => e.slug));
  const fallback = of.envs.find((e) => e.slug === "production") ?? of.envs.at(-1)!;

  const remove = async () => {
    const from = await askWhere({
      title: `Delete ${s.key}?`,
      envs: set.filter((e) => of.may(e.slug)),
      open: editing ?? asked.env,
      says: (envs) => {
        const loses = readers(services, s.path, envs.map((e) => e.slug)).map((u) => u.name);
        return [`It goes from ${places(envs, of.envs.length)}.`, loses.length && `${listed(loses)} won't have it after the next deploy.`, reads && `${reads}.`].filter(Boolean).join(" ");
      },
      action: "Delete",
      danger: true,
      name: s.key,
    });
    if (!from) return;
    const ok = await write(
      set.filter((e) => from.includes(e.slug)).map((e) => ({ env: e.slug, path: s.path, ops: [{ op: "delete", key: s.key, if_version: s.cells[e.slug]!.version, ...(s.cells[e.slug]!.personal && { type: "personal" as const }) }] })),
      { done: `Deleted ${s.key}${from.length < set.length ? ` in ${listed(from.map(nameOf))}` : ""}`, failed: `Couldn't delete ${s.key}`, message: `deleted ${s.key}` },
    );
    if (ok && !s.required && from.length === set.length) close();
  };
  const rotate = async (open = editing ?? asked.env) => {
    // Its login's other names get the new one too: a password beside its address, a key beside its certificate.
    const same = (await api.rotations().catch(() => [])).filter((r) => r.path === s.path && r.keys.includes(s.key));
    const tooIn = (envs: readonly string[]) => [...new Set(same.filter((r) => envs.includes(r.environment)).flatMap((r) => r.keys))].filter((k) => k !== s.key);
    const into = await askWhere({
      title: `Rotate ${s.key}?`,
      envs: turns,
      open,
      says: (envs) => {
        const too = tooIn(envs.map((e) => e.slug));
        const works = Math.min(...envs.map((e) => overlap(s.cells[e.slug]!.link!, came.source(s.cells[e.slug]!.link!))));
        return `roll makes a new one now in ${listed(envs.map((e) => e.name))}${too.length ? `, for ${listed(too)} too` : ""}. ${sayOverlap(works)}.`;
      },
      action: "Rotate",
      name: s.key,
    });
    if (!into) return;
    const too = tooIn(into);
    try {
      for (const e of turns.filter((e) => into.includes(e.slug))) await toDo(`Rotate ${s.key} in ${e.name}`, () => api.rotate(e.slug, s.key, s.path));
      showNotice({ text: `${listed([s.key, ...too])} ${too.length ? "were" : "was"} rotated` });
    } catch (e) {
      noticeFailed(`Couldn't rotate ${s.key}`, e);
    }
    of.changed();
  };
  // A note or a tag is a new version too, of the same value.
  const since = (env: string) => past.value?.find((p) => p.envs.includes(env) && p.what.some((w) => w === "added" || w === "changed" || w === "rotated" || w === "link"))?.at;
  const fresh = (env: string): [string, () => void] | undefined => {
    const cell = s.cells[env];
    if (!cell || !of.may(env)) return undefined;
    if (cell.link) return canRotate(cell.link) ? ["Rotate it", () => void rotate(env)] : undefined;
    return cell.source === "import" ? undefined : ["Change it", () => edit(env)];
  };
  const purge = async () => {
    const old = set.filter((e) => !s.cells[e.slug]!.personal && s.cells[e.slug]!.version > 1);
    const from = await askWhere({
      title: `Destroy the older values of ${s.key}?`,
      envs: old,
      open: editing ?? asked.env,
      says: (envs) => `Those in ${listed(envs.map((e) => e.name))} are gone and can't be brought back. The history keeps who changed it and when.`,
      action: "Destroy them",
      danger: true,
      name: s.key,
    });
    if (!from) return;
    try {
      for (const e of old.filter((e) => from.includes(e.slug))) await toDo(`Destroy older values of ${s.key} in ${e.name}`, () => api.purge(e.slug, s.key, s.path));
      showNotice({ text: `The older values of ${s.key} are gone` });
    } catch (e) {
      noticeFailed("Couldn't destroy them", e);
    }
    void heard.again();
  };
  const fine = async (f: Finding[], reason: DismissReason) => {
    try {
      for (const one of f) await api.dismissFinding(one, reason);
      showNotice({ text: `${s.key} won't be listed for that again`, action: { label: "Undo", run: () => void Promise.all(f.map((one) => api.reopenFinding(one))).then(of.changed, (e) => noticeFailed("Couldn't undo it", e)) } });
    } catch (e) {
      noticeFailed("Couldn't do that", e);
    }
    of.changed();
  };

  return (
    <Panel
      title={<code title={s.key}>{s.key}</code>}
      close={close}
      tools={
        <Menu>
          <MenuTrigger className="sk-button sk-icon" aria-label="More for this secret">
            {copied ? <Check /> : <Ellipsis />}
          </MenuTrigger>
          <MenuPopup align="end">
            <MenuItem
              onClick={() => {
                const ref = rollRef(set.includes(fallback) ? fallback.slug : (set[0] ?? fallback).slug, s.path, s.key);
                if (ref) copy(ref);
                else void copyOrSay(s.key);
              }}
            >
              <Copy />
              Copy reference
            </MenuItem>
            {set.some((e) => of.opens(e.slug) && !never.includes(e.slug)) && (
              <MenuItem onClick={() => setDoing("share")}>
                <Share2 />
                Share by a link
              </MenuItem>
            )}
            {mayOwn && ownable(of, s).length > 0 && (
              <MenuItem onClick={() => setDoing("mine")}>
                <Me />
                Use my own value
              </MenuItem>
            )}
            {turns.length > 0 && (
              <MenuItem onClick={() => void rotate()}>
                <RotateCw />
                Rotate now
              </MenuItem>
            )}
            {set.some((e) => of.may(e.slug)) && (
              <MenuItem onClick={() => go({ everywhere: s.key })}>
                <Siren />
                It leaked
              </MenuItem>
            )}
            {fair.length > 0 && (
              <MenuSub>
                <MenuSubTrigger>
                  <ShieldCheck />
                  Not a problem
                </MenuSubTrigger>
                <MenuSubPopup>
                  {reasons.map(([reason, name]) =>
                    reason !== "revoked" || fair.some((f) => f.issue === "leaked") ? (
                      <MenuItem key={reason} onClick={() => void fine(fair, reason)}>
                        {name}
                      </MenuItem>
                    ) : null,
                  )}
                </MenuSubPopup>
              </MenuSub>
            )}
            {can.manage && set.some((e) => !s.cells[e.slug]!.personal && s.cells[e.slug]!.version > 1) && (
              <MenuItem onClick={() => void purge()}>
                <Eraser />
                Destroy older values
              </MenuItem>
            )}
            {can.manage && set.length > 0 && (
              <>
                <MenuSeparator />
                <MenuItem variant="destructive" onClick={() => void remove()}>
                  <Trash2 />
                  Delete
                </MenuItem>
              </>
            )}
          </MenuPopup>
        </Menu>
      }
    >
      <div className="sk-scroll">
        {(s.path !== "/" || note) && <p className="sk-note">{[folderOf(s), note].filter(Boolean).join(" · ")}</p>}
        {coming.map((a) => (
          <div className="sk-wrong" data-calm="" key={askId(a)}>
            {says(a)}
            <button className="sk-button sk-outline" onClick={() => go({ place: "approvals", item: null, ask: askId(a) })}>
              {forYou(a) ? "Look" : "Open"}
            </button>
          </div>
        ))}
        {left && can.anywhere.change && (left.live || !wrong.some((t) => t.issue === "leaked")) && (
          <div className="sk-wrong" data-calm="">
            {left.live ? "Its new value isn't in every place yet. Don't end the old one" : "It was replaced. The old one may still work"}
            <button className="sk-button sk-outline" onClick={() => go({ everywhere: s.key })}>
              See what's left
            </button>
          </div>
        )}
        {wrong.map((t) => (
          <div className="sk-wrong" key={t.issue}>
            {saying(t, nameOf, aboutIt)}
            {t.issue === "leaked" &&
              !left?.live &&
              (t.envs.some(of.may) ? (
                <button className="sk-button sk-outline" onClick={() => go({ everywhere: s.key })}>
                  Replace it everywhere
                </button>
              ) : (
                <span>
                  It needs a new one. <AskAdmins environment={{ name: t.envs[0] }} />
                </span>
              ))}
          </div>
        ))}
        {decoy && !wrong.some((t) => t.issue === "decoy_used") && <div className="sk-wrong" data-calm="">A decoy: it opens nothing, and you hear when somebody tries it</div>}
        {doing === "share" && <Share room={room} close={() => setDoing(undefined)} />}
        {doing === "mine" && <Mine room={room} close={() => setDoing(undefined)} />}
        <div className="sk-values">
          {list.map((run) => (
            <Value key={run.envs[0].slug} room={room} run={run} takes={details?.[run.envs[0].slug]?.references ?? none} services={services} one={one} editing={editing} edit={edit} />
          ))}
        </div>
        {(covered.length > 0 || lacking.length > 0) && (
          <p className="sk-note">
            {covered.length > 0 && `You can't see ${covered.length < set.length ? `the value in ${listed(covered.map((e) => e.name))}` : "its value"}. `}
            {lacking.length > 0 && `It's missing in ${listed(lacking.map((e) => e.name))}, and you can't add it there. `}
            <AskAdmins environment={{ name: (covered.find((e) => can.in({ name: e.slug }).ask.contents) ?? covered[0] ?? lacking[0]).slug }} />
          </p>
        )}
        {(who.length > 0 || reads) && (
          <section>
            <h3>Used by</h3>
            {who.length > 0 && <UsedBy who={who} s={s} of={of} can={can} again={apps.again} />}
            {reads && <p className="sk-note">{reads}</p>}
          </section>
        )}
        {set.some((e) => s.cells[e.slug]!.link?.mode === "dynamic") && <Working room={room} />}
        <div className="sk-folds">
          {details && <Details room={room} about={details} />}
          {can.manage && <Reaches room={room} since={since} change={fresh} />}
        </div>
        {!!past.value?.length && (
          <section>
            <h3>History</h3>
            <ul>
              {(all ? past.value : past.value.slice(0, 4)).map((p) => (
                <Line key={pastKey(p)} room={room} p={p} one={one} />
              ))}
            </ul>
            {past.value.length > 4 && (
              <button className="sk-button sk-more" aria-expanded={all} onClick={() => setAll(!all)}>
                {all ? "Show less" : many(past.value.length - 4, "older one")}
              </button>
            )}
          </section>
        )}
        {past.error && !past.value && <Unread what="its history" error={past.error} again={past.again} />}
      </div>
    </Panel>
  );
}
