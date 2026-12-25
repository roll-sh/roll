import { useEffect, useSyncExternalStore } from "react";
import { ArrowUpRight } from "lucide-react";
import { Link } from "@/components/link";
import { useKnown } from "@/lib/known";
import { showNotice } from "@/lib/notice";
import type { PlacedResource, ResourceKind, WorkspaceProject } from "@/lib/workspace-api";
import { manages } from "@/lib/workspace-members";
import { changedAt, madeBy, passwordAt, SECRETS, signs, withPast, type Made, type Whose } from "./keys";
import { openTeam } from "./open";
import { BACK, openedAt, openedBy, type Opened } from "./opened";
import { useCards } from "./parts";
import { list, whose } from "./words";
import "./team.css";

/** What somebody who's out may still know: whose passwords, and the project's secrets. Never a value. */
export type Left = Pick<Made, "knows" | "secrets">;
export const some = (left?: Left): left is Left => !!left && (left.knows.length > 0 || !!left.secrets);

/** What's pressed at a card's line, by what its page can do. */
const does = (card: string, name: string) => (signs(card) ? ["Change them", `Change ${whose(name)} signing keys`] : ["New password", `New password for ${name}`]);

type Of = {
  /** Told apart from another time they were asked for (ms). */
  at: number;
  done: ReadonlySet<string>;
  /** Ticks it, or takes the tick back. */
  tick: (id: string, on: boolean) => void;
  /** When it says it was last changed. */
  heard: (id: string, changed: number | null) => void;
};
type RowProps = Of & { id: string; name: string; says?: string; href?: string; does: string; label?: string };

function Row({ id, name, says, href, does, label, at, done, tick, heard }: RowProps) {
  const [kind, ref] = apart(id);
  const read = Object.hasOwn(changedAt, kind) ? changedAt[kind as keyof typeof changedAt] : undefined;
  const changed = useKnown<number | null | undefined>(read ? `changed:${id}#${at}` : null, { every: 15_000, read: () => read!(ref) }).value;
  useEffect(() => {
    if (changed !== undefined) heard(id, changed);
  }, [changed]);
  const over = done.has(id);
  return (
    <li className="tw-change" data-done={over || undefined}>
      <label>
        <input type="checkbox" checked={over} onChange={() => tick(id, !over)} />
        <span title={name}>
          {name}
          {says && <small>{says}</small>}
        </span>
      </label>
      {href && (
        // In a tab of its own: the others here are still to do.
        <Link href={href} target="_blank" aria-label={label} className="tw-small">
          {does} <ArrowUpRight size={14} strokeWidth={1.5} />
        </Link>
      )}
    </li>
  );
}

const readable = ({ backup, opened, whole }: Opened) => (backup ? "They took a backup of all of them" : opened ? `${whole ? opened : `At least ${opened}`} opened in ${BACK} days` : "They could read them");
type Card = { card: string; name: string };
/** A line for everything somebody may still know, each with the page that changes it, and a tick once it's done. */
function ToChange({ project, cards, secrets, ...of }: Of & { project: string; cards: readonly Card[]; secrets?: Opened }) {
  return (
    <ul className="tw-changes">
      {cards.map(({ card, name }) => {
        const [press, label] = does(card, name);
        return <Row key={card} {...of} id={card} name={`${whose(name)} ${signs(card) ? "signing keys" : "password"}`} href={passwordAt(project, card)} does={press} label={label} />;
      })}
      {secrets && <Row {...of} id={secretsOf(project)} name="Secrets" says={readable(secrets)} href={openedAt(project, secrets)} does={secrets.by.length ? "Secrets they opened" : "Who opened what"} />}
    </ul>
  );
}
/** The same for one project of several somebody just went from. What's ticked here is ticked on the project's own list. */
export function ToChangeIn({ project, cards, secrets }: { project: string; cards: readonly Card[]; secrets?: Opened }) {
  const { out, tick, heard } = useOut(project);
  return out ? <ToChange project={project} cards={cards} secrets={secrets} at={out.at} done={out.done} tick={tick} heard={heard} /> : null;
}

const apart = (id: string) => [id.slice(0, id.indexOf(":")), id.slice(id.indexOf(":") + 1)] as const;
const secretsOf = (project: string) => `${SECRETS}:${project}`;
type Out = { at: number; who: string[]; left: Left; done: ReadonlySet<string>; /** When each was last changed as it said first, which is how it was when they went. */ was: { [id: string]: number | null } };
/**
 * What's still to change, project by project, until somebody says it's done or everything is ticked.
 * Closing the panel in between, a new tab or coming back tomorrow loses nothing: it's kept in this
 * browser. Names and which cards, never what anybody knows.
 */
const kept = new Map<string, Out | undefined>();
const readers = new Set<() => void>();
const PLACE = "roll.out.";
const whole = (project: string, { left, done }: Pick<Out, "left" | "done">) => [...left.knows, ...(left.secrets ? [secretsOf(project)] : [])].every((id) => done.has(id));
function stored(project: string): Out | undefined {
  try {
    const was = JSON.parse(localStorage.getItem(PLACE + project) ?? "null") as (Omit<Out, "done"> & { done: string[] }) | null;
    if (!was?.left?.knows || !was.who || !was.was) return undefined;
    const out = { ...was, done: new Set(was.done) };
    return whole(project, out) ? undefined : out;
  } catch {
    return undefined;
  }
}
function outOf(project: string) {
  if (!kept.has(project)) kept.set(project, stored(project));
  return kept.get(project);
}
function put(project: string, out?: Out) {
  kept.set(project, out);
  try {
    if (out) localStorage.setItem(PLACE + project, JSON.stringify({ ...out, done: [...out.done] }));
    else localStorage.removeItem(PLACE + project);
  } catch {
    // Storage is blocked: it lasts until the page is loaded again.
  }
  readers.forEach((read) => read());
}
const subscribe = (read: () => void) => {
  /** Changed in another tab. */
  const elsewhere = ({ key }: StorageEvent) => {
    if (!key?.startsWith(PLACE)) return;
    kept.set(key.slice(PLACE.length), stored(key.slice(PLACE.length)));
    read();
  };
  readers.add(read);
  addEventListener("storage", elsewhere);
  return () => {
    readers.delete(read);
    removeEventListener("storage", elsewhere);
  };
};
/** Somebody went. While others' passwords are still to change it's one list, and what the new one knew is open again, but for what's `done`. */
export function wentOut(project: string, who: string, left: Left, done: readonly string[] = []) {
  if (!some(left)) return;
  const was = outOf(project);
  const theirs = (id: string) => (id === secretsOf(project) ? !!left.secrets : left.knows.includes(id));
  const [a, b] = [was?.left.secrets, left.secrets];
  put(project, {
    at: Date.now(),
    who: [...new Set([...(was?.who ?? []), who])],
    left: {
      knows: [...new Set([...(was?.left.knows ?? []), ...left.knows])],
      secrets: a && b ? { could: a.could || b.could, backup: a.backup || b.backup, opened: Math.max(a.opened, b.opened), by: [...new Set([...a.by, ...b.by])] } : (a ?? b),
    },
    done: new Set([...[...(was?.done ?? [])].filter((id) => !theirs(id)), ...done]),
    was: Object.fromEntries(Object.entries(was?.was ?? {}).filter(([id]) => !theirs(id))),
  });
}
/** What people who are out may still know here, and how it's told. */
export function useOut(project: string) {
  const out = useSyncExternalStore(subscribe, () => outOf(project), () => undefined);
  return {
    out,
    tick: (id: string, on: boolean) => {
      const now = outOf(project);
      if (now) put(project, { ...now, done: new Set(on ? [...now.done, id] : [...now.done].filter((x) => x !== id)) });
    },
    heard: (id: string, changed: number | null) => {
      const now = outOf(project);
      if (!now || now.was[id] === changed) return;
      put(project, { ...now, was: { ...now.was, [id]: changed }, done: id in now.was ? new Set([...now.done, id]) : now.done });
    },
    close: () => put(project),
  };
}

/** Opens the list again from the line that says `who` went at `went`: worked out anew, with what was changed since ticked. */
export async function lookBack(project: WorkspaceProject, on: readonly PlacedResource[], who: Whose & { handle: string }, went: number) {
  if (!outOf(project.id)?.who.includes(who.handle)) {
    const all = await withPast(project.id, [who]);
    const [{ knows, unheard }, secrets] = await Promise.all([madeBy(all, on), openedBy(project.id, all)]);
    if (unheard.length) throw new Error("not every card answered");
    const done = await Promise.all(
      knows.map(async (card) => {
        const [kind, ref] = apart(card);
        const last = await changedAt[kind as ResourceKind]?.(ref).catch(() => undefined);
        return last && last > went ? [card] : [];
      }),
    ).then((all) => all.flat());
    if (whole(project.id, { left: { knows, secrets }, done: new Set(done) }))
      return void showNotice({ text: knows.length ? `Everything ${who.handle} could see here was changed since.` : `${who.handle} couldn't see a password or a secret here.` });
    wentOut(project.id, who.handle, { knows, secrets }, done);
  }
  openTeam({ what: "people" });
}

/** After somebody is out. */
export function StillKnows({ project }: { project: WorkspaceProject }) {
  const { out, tick, heard, close } = useOut(project.id);
  const card = useCards(project);
  if (!out || !manages(project.role)) return null;
  return (
    <div className="tw-knows">
      <p role="status">Change what {list(out.who)} may still know:</p>
      <ToChange project={project.id} cards={out.left.knows.map((c) => ({ card: c, name: card(c).name }))} secrets={out.left.secrets} at={out.at} done={out.done} tick={tick} heard={heard} />
      <button type="button" className="tw-small" onClick={close}>
        Done
      </button>
    </div>
  );
}
