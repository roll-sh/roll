import { ChevronRight } from "lucide-react";
import { useEffect, useState, type ReactNode } from "react";
import { orgsApi, type Org } from "@/lib/orgs-api";
import { useKept } from "../agents/ui/kept";
import { ShellDialog } from "../lazy-dialogs";
import { Connecting } from "../loading";
import { ago, envName } from "../resource/service/words";
import { btn, danger } from "../ui";
import { endKeys, MANY, signs, type MadeKey } from "../workspace/team/keys";
import { Several } from "../workspace/team/made-keys";
import { lent, lentSaid } from "../workspace/team/role";
import { knewIn } from "../workspace/team/opened";
import { ToChangeIn, wentOut } from "../workspace/team/to-change";
import { list } from "../workspace/team/words";
import { readLeaving, saysEnds, toEnd, toEndRole, type Leaving, type LeftIn, type LeftKey, type LeftYes } from "./leaving";

/** Who goes: somebody else, or the one who asks. */
export type Goes = { user: string; handle: string; me?: boolean };
/** How long the question waits for the list (ms). */
const PATIENCE = 8_000;
/** From how many keys on each project has a press of its own for all of its keys. */
const EACH = 10;
/** How many projects' passwords are named before they're only counted. */
const NAMED = 3;

const FINE = "text-[12.5px] text-muted";
const TEXT_BUTTON = "min-h-6 text-[12.5px] text-accent hover:underline";
const ROW = "-mx-2 flex min-h-9 items-center gap-2.5 rounded-lg px-2 max-sm:min-h-11";
const them = (n: number) => (n === 1 ? "it" : "them");
const cardOf = (c: LeftIn["knows"][number]) => `${c.kind}:${c.ref}`;
/** "main and cache in shop, contacts in crm": the first projects by name, the rest counted. */
function places(of: LeftIn[]) {
  const n = of.reduce((sum, p) => sum + p.knows.length, 0);
  const named = of.length > NAMED + 1 ? of.slice(0, NAMED) : of;
  const more = n - named.reduce((sum, p) => sum + p.knows.length, 0);
  return `${named.map((p) => `${list(p.knows.map((c) => c.name))} in ${p.name}`).join(", ")}${more ? `, and ${more} more in ${of.length - named.length} other projects` : ""}`;
}
/** What it is and when it was last used, under a key's name. */
const about = (k: LeftKey) => [k.card, k.opens === "browser" && "for a web page", k.opens === "deploy" && envName(k.id), k.used_at === null ? "never used" : k.used_at && `used ${ago(k.used_at)}`].filter(Boolean).join(", ");

/** What they have because of that yes, and who else gave one. */
const aboutYes = (y: LeftYes) => [lentSaid(y, envName), y.others.length > 0 && `${list(y.others)} said yes too`].filter(Boolean).join(", ");

const Tick = ({ on, busy, flip, children }: { on: boolean; busy: boolean; flip: () => void; children: ReactNode }) => (
  <label className={`${ROW} cursor-pointer hover:bg-fg/[0.05] max-sm:py-1.5`}>
    <input type="checkbox" className="size-4 shrink-0 accent-accent" disabled={busy} checked={on} onChange={flip} />
    {children}
  </label>
);
/** One line's name, and what's known about it: beside it, or under it on a phone. */
const Words = ({ name, about }: { name: string; about: string }) => (
  <span className="flex min-w-0 flex-1 items-center gap-x-2.5 max-sm:flex-col max-sm:items-start">
    <span title={name} className="min-w-0 max-w-full truncate text-fg">
      {name}
    </span>
    <span className={`sm:ml-auto sm:max-w-[70%] sm:shrink-0 sm:text-right ${FINE}`}>{about}</span>
  </span>
);

/**
 * Taking somebody out of an organisation, or leaving it: one question for all its projects. It says
 * what ends with them, names the keys they made that go on working, and whose shared password they may
 * know. No key is ended unless it's ticked: something may run on it. A role somebody else has because of
 * their yes is ticked: only a person has it.
 */
export function OutOfOrg({ org, who, close, out }: { org: Org; who: Goes | null; close: () => void; /** They're out. */ out: () => unknown }) {
  const kept = useKept(who);
  return kept.value && <Question key={kept.key} open={kept.open} onExited={kept.onExited} org={org} who={kept.value} close={close} out={out} />;
}

function Question({ open, onExited, org, who, close, out }: { open: boolean; onExited: () => void; org: Org; who: Goes; close: () => void; out: () => unknown }) {
  const { me } = who;
  const [found, setFound] = useState<Leaving | null>();
  const [failed, setFailed] = useState(false);
  const [asked, ask] = useState(0);
  const [ticked, tick] = useState<ReadonlySet<string>>(new Set());
  /** Unticked roles: these go on. */
  const [stay, keep] = useState<ReadonlySet<string>>(new Set());
  const [busy, setBusy] = useState(false);
  const [wrong, setWrong] = useState<string | null>(null);
  const openedIn = ({ secrets }: LeftIn) => secrets && { ...secrets, by: secrets.opened || secrets.backup ? [who.user] : [] };
  /** They're out, and this is left: keys that wouldn't end, and passwords to change. */
  const [after, setAfter] = useState<{ still: MadeKey[] }>();

  useEffect(() => {
    let alive = true;
    const late = setTimeout(() => setFailed(true), PATIENCE);
    readLeaving(org.id, me ? "me" : who.user).then(
      (l) => alive && (clearTimeout(late), setFailed(false), setFound(l)),
      () => alive && (clearTimeout(late), setFailed(true)),
    );
    return () => {
      alive = false;
      clearTimeout(late);
    };
  }, [org.id, who.user, me, asked]);

  const name = org.display_name || org.name;
  // Who leaves by themselves isn't asked about others' roles, as on a project's page.
  const projects = (found?.projects ?? []).map((p) => ({ ...p, yeses: me || !p.can_end ? [] : (p.yeses ?? []).filter((y) => lent({ ...y, state: "active" })) }));
  const keys = projects.flatMap((p) => (p.can_end ? p.keys : [])).flatMap((k) => toEnd(k) ?? []);
  const all = projects.reduce((n, p) => n + p.keys.length, 0);
  const yeses = projects.reduce((n, p) => n + p.yeses.length, 0);
  const end = keys.filter((k) => ticked.has(k.id));
  const over = projects.flatMap((p) => p.yeses.filter((y) => !stay.has(y.id)).map((y) => toEndRole(p.name, y)));
  const ends = [end.length && (end.length === 1 ? "1 key" : `${end.length} keys`), over.length && (over.length === 1 ? "1 role" : `${over.length} roles`)].filter(Boolean).join(" and ");
  const knows = projects.filter((p) => p.knows.length > 0 || p.secrets);
  // Passwords, and apart from them the signing keys of Tasks servers.
  const only = (keys: boolean) => knows.map((p) => ({ ...p, knows: p.knows.filter((c) => signs(cardOf(c)) === keys) })).filter((p) => p.knows.length > 0);
  const [passwords, signing] = [only(false), only(true)];
  const secrets = projects.flatMap(({ name, secrets }) => (secrets ? [{ name, secrets }] : []));
  const count = passwords.reduce((n, p) => n + p.knows.length, 0);
  const flipped = (id: string) => (was: ReadonlySet<string>) => (was.has(id) ? new Set([...was].filter((x) => x !== id)) : new Set([...was, id]));
  const again = () => (setFailed(false), ask((n) => n + 1));

  const go = async () => {
    setBusy(true);
    setWrong(null);
    try {
      if (me) {
        // Once out they can't end a key any more, so that comes first.
        const still = await endKeys(end);
        if (still.length) throw new Error(`You're still in ${name}: ${list(still.map((k) => k.name))} couldn't be ended. Try again, or untick ${them(still.length)}.`);
        await orgsApi.leave(org.id);
        await out();
        return close();
      }
      await orgsApi.removeMember(org.id, who.user);
      const still = await endKeys([...end, ...over]);
      void out();
      if (!still.length && !knows.length) return close();
      // Each project keeps its own list, for whoever closes this one before everything is changed.
      for (const p of knows) wentOut(p.id, who.handle, { knows: p.knows.map(cardOf), secrets: openedIn(p) });
      setAfter({ still });
    } catch (e) {
      setWrong(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  const retry = async () => {
    if (busy) return;
    setBusy(true);
    setAfter({ still: await endKeys(after!.still) });
    setBusy(false);
  };

  if (after)
    return (
      <ShellDialog
        open={open}
        onClose={close}
        onExited={onExited}
        busy={busy}
        className="w-[min(520px,100%)]"
        title={`${who.handle} is out of ${name}`}
        footer={
          <button type="button" className={btn} autoFocus onClick={close}>
            Done
          </button>
        }
      >
        <div className="space-y-4 text-[13px] text-soft" role="status">
          {after.still.length > 0 && (
            <p>
              <span className="text-danger">
                {list(after.still.map((k) => `${k.name} (${k.card})`))} still {after.still.length === 1 ? "goes" : "go"} on: ending {them(after.still.length)} didn&apos;t go through.
              </span>{" "}
              <button type="button" className={TEXT_BUTTON} aria-disabled={busy} onClick={() => void retry()}>
                Try again
              </button>
            </p>
          )}
          {knows.length > 0 && <p>Change what {who.handle} may still know:</p>}
          {knows.map((p) => (
            <div key={p.id}>
              <h3 className="text-[13px] font-medium text-fg">{p.name}</h3>
              <ToChangeIn project={p.id} cards={p.knows.map((c) => ({ card: cardOf(c), name: c.name }))} secrets={openedIn(p)} />
            </div>
          ))}
        </div>
      </ShellDialog>
    );

  const sure = me ? "Leave" : "Remove";
  const reading = found === undefined && !failed;
  const unheard = projects.flatMap((p) => p.unheard.map((c) => `${c} in ${p.name}`));
  const unnamed = projects.filter((p) => p.unnamed > 0);
  const several = found?.several ?? 0;
  /** Whoever leaves runs few of them, and has nothing to change there. */
  const unchecked = me ? 0 : (found?.unchecked ?? 0);
  const unsure = [unnamed.length, several, unchecked].filter(Boolean).length;
  return (
    <ShellDialog
      open={open}
      onClose={close}
      onExited={onExited}
      busy={busy}
      className="w-[min(520px,100%)]"
      title={me ? `Leave ${name}?` : `Remove ${who.handle} from ${name}?`}
      lead={found ? saysEnds(found, !!me) : me ? "You lose its projects and repositories, and your tokens confined to them stop working." : "They lose its projects and repositories, and their tokens confined to them stop working."}
      footer={
        <>
          {wrong && (
            <p role="alert" className="mr-auto min-w-0 text-[12.5px] text-danger">
              {wrong}
            </p>
          )}
          <button type="button" autoFocus disabled={busy} onClick={close} className="h-8 rounded-md px-3 text-[12.5px] text-muted hover:bg-fg/[0.05] hover:text-fg">
            Cancel
          </button>
          <button type="button" className={`${danger} aria-disabled:opacity-40`} disabled={reading} aria-disabled={busy} onClick={() => busy || void go()}>
            {busy ? (me ? "Leaving…" : "Removing…") : ends ? `${sure} and end ${ends}` : sure}
          </button>
        </>
      }
    >
      <div className="space-y-4 text-[13px] text-soft">
        {reading && <Connecting shape="lines" rows={3} label={`Looking for keys ${me ? "you" : who.handle} made`} />}
        {failed && (
          <p className={FINE}>
            Couldn&apos;t read which keys {me ? "you" : who.handle} made. They go on working.{" "}
            <button type="button" className={TEXT_BUTTON} onClick={again}>
              Try again
            </button>
          </p>
        )}
        {all + yeses > 0 && (
          <div className="space-y-1">
            {all > 0 && (
              <p>
                {me ? "You" : who.handle} made {all === 1 ? "a key that goes" : `${all} keys that go`} on working.{keys.length > 0 ? " Tick what should end now." : ` ${projects.length === 1 ? `An admin of ${projects[0].name}` : "A project's admin"} can end ${them(all)}.`}{" "}
                {keys.length >= MANY && (
                  <button type="button" className={TEXT_BUTTON} disabled={busy} onClick={() => tick(end.length === keys.length ? new Set() : new Set(keys.map((k) => k.id)))}>
                    {end.length === keys.length ? "Untick all" : `Tick all ${keys.length}`}
                  </button>
                )}
              </p>
            )}
            {yeses > 0 && (
              <p>
                {who.handle} said yes to {yeses === 1 ? "a role that still runs. Untick it if it should go on." : `${yeses} roles that still run. Untick what should go on.`}
              </p>
            )}
          </div>
        )}
        {projects
          .filter((p) => p.keys.length + p.yeses.length > 0)
          .map((p) => {
            const its = p.can_end ? p.keys.flatMap((k) => toEnd(k)?.id ?? []) : [];
            const whole = its.every((id) => ticked.has(id));
            return (
              <fieldset key={p.id} className="relative min-w-0">
                <legend className={`max-w-full truncate font-medium text-fg ${its.length > 1 ? "pr-20" : ""}`}>{p.name}</legend>
                {keys.length >= EACH && its.length > 1 && its.length < keys.length && (
                  <button type="button" aria-label={`${whole ? "Untick" : "Tick"} all ${its.length} in ${p.name}`} className="absolute -top-[22px] right-0 min-h-6 text-[12.5px] text-muted hover:text-fg" disabled={busy} onClick={() => tick((was) => new Set(whole ? [...was].filter((id) => !its.includes(id)) : [...was, ...its]))}>
                    {whole ? "Untick" : "Tick"} all {its.length}
                  </button>
                )}
                {p.keys.map((k) => {
                  const way = p.can_end ? toEnd(k) : undefined;
                  const words = <Words name={k.name} about={about(k)} />;
                  return way ? (
                    <Tick key={way.id} on={ticked.has(way.id)} busy={busy} flip={() => tick(flipped(way.id))}>
                      {words}
                    </Tick>
                  ) : (
                    <div key={`${k.opens}:${k.ref}:${k.id}`} className={ROW}>
                      {words}
                    </div>
                  );
                })}
                {keys.length > 0 && p.keys.length > 0 && !p.can_end && <p className={FINE}>An admin of {p.name} can end {them(p.keys.length)}.</p>}
                {p.yeses.map((y) => (
                  <Tick key={y.id} on={!stay.has(y.id)} busy={busy} flip={() => keep(flipped(y.id))}>
                    <Words name={`${y.handle}'s role`} about={aboutYes(y)} />
                  </Tick>
                ))}
              </fieldset>
            );
          })}
        {count > 0 && (
          <p>
            {me ? "You" : who.handle} may still know the {count === 1 ? "password" : "passwords"} of {places(passwords)}.{!me && ` Change ${them(count)} right after.`}
          </p>
        )}
        {signing.length > 0 && (
          <p>
            {me ? "You" : who.handle} may still know the signing keys of {places(signing)}, and could send your apps calls that look like they come from there.{!me && " Switch them right after."}
          </p>
        )}
        {secrets.length > 0 && (
          <p>
            {knewIn(me ? "You" : who.handle, secrets, count + signing.length > 0)}
            {!me && " Change the ones that matter right after."}
          </p>
        )}
        {unheard.length > 0 && (
          <p role="status" className={FINE}>
            Couldn&apos;t read {list(unheard)}, so something may be missing.{" "}
            <button type="button" className={TEXT_BUTTON} onClick={again}>
              Try again
            </button>
          </p>
        )}
        {unsure > 0 && (
          <details className={`group ${FINE}`}>
            <summary className="flex min-h-6 w-fit cursor-pointer list-none items-center gap-1 rounded-sm hover:text-fg [&::-webkit-details-marker]:hidden">
              {unsure === 1 ? "1 thing" : `${unsure} things`} we couldn&apos;t check
              <ChevronRight className="size-3.5 transition-transform duration-150 group-open:rotate-90 motion-reduce:transition-none" strokeWidth={1.5} />
            </summary>
            <div className="mt-1 space-y-1">
              {unnamed.length > 0 && <p>Some keys in {list(unnamed.map((p) => p.name))} don&apos;t say who made them.</p>}
              {several > 0 && (
                <p>
                  <Several n={several} />
                </p>
              )}
              {unchecked > 0 && <p>{unchecked === 1 ? "1 project's secrets: only its" : `${unchecked} projects' secrets: only their`} admins can see who opened them.</p>}
            </div>
          </details>
        )}
      </div>
    </ShellDialog>
  );
}
