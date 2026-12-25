import { useState } from "react";
import type { Reach } from "@/lib/access-api";
import { useKnown } from "@/lib/known";
import { useProjectCan } from "@/lib/project-can";
import { canDo, type WorkspaceProject } from "@/lib/workspace-api";
import { KIND_PRODUCT } from "@/lib/workspace-resources";
import { CostOf, mark, onlyAdmins, useCost, type Marked } from "./cost";
import type { Person } from "./people";
import { list } from "./words";

/** Protecting a card from where somebody is let in: which one is asked about, and what was done here, to be taken back. */
export function useProtect(project: WorkspaceProject) {
  const { said, again } = useProjectCan(project);
  const [asking, set] = useState<Marked>();
  /** What was protected here, by card: it and the branches that went with it. Empty once it's taken back. */
  const [done, setDone] = useState<Record<string, string[]>>({});
  const [busy, setBusy] = useState(false);
  const [wrong, setWrong] = useState<{ key: string; says: string }>();
  /** Whose question was put away, so its button has the focus again. */
  const [last, setLast] = useState("");
  const change = async (card: Marked, ids: string[], to: boolean) => {
    setBusy(true);
    setWrong(undefined);
    const { went, why } = await mark(card.kind, ids, to);
    if (why) setWrong({ key: card.key, says: `${went.length ? `${card.name} is ${to ? "protected" : "open again"}, but not all of its branches.` : `${card.name} is still ${to ? "open" : "protected"}.`} ${why}` });
    if (went.length || !why) set(undefined);
    if (went.length) {
      setDone((was) => ({ ...was, [card.key]: to ? went : (was[card.key] ?? []).filter((id) => !went.includes(id)) }));
      again();
    }
    setLast(card.key);
    setBusy(false);
  };
  return {
    asking,
    busy,
    wrong,
    last,
    /** `undefined`: rolld didn't say. */
    is: (key: string) => (done[key] ? done[key].length > 0 : (said?.resources[key]?.protected ?? undefined)),
    here: (key: string) => !!done[key]?.length,
    /** Whether the project's people reach it by their role. `undefined`: the server didn't say. */
    members: (key: string) => said?.resources[key]?.members,
    /** Whether whoever looks may. `undefined` until it's known. */
    may: (key: string) => said && canDo(said, key, undefined, "admin") === "yes",
    ask: (card?: Marked) => (card || setLast(asking?.key ?? last), setWrong(undefined), set(card)),
    /** Somebody else is let in now. */
    fresh: () => (setLast(""), setWrong(undefined), set(undefined)),
    protect: (card: Marked, branches: string[]) => change(card, [card.ref, ...branches], true),
    undo: (card: Marked) => change(card, done[card.key], false),
  };
}
export type Protect = ReturnType<typeof useProtect>;

/** Who could, for somebody who can't. */
function Others({ card }: { card: Marked }) {
  const { value } = useKnown<Reach>(`/v1/access/reach?${new URLSearchParams({ product: KIND_PRODUCT[card.kind], resource: card.ref, action: "admin", limit: "500" })}`);
  if (!value) return null;
  const who = value.lines.filter((l) => ["person", "admin"].includes(l.kind) && l.handle).map((l) => l.handle!);
  return <small>{who.length ? `${list(who).replace(/ and (?=[^ ]+$)/, " or ")} can protect it` : "Whoever runs roll for you can protect it"}</small>;
}

function Question({ card, project, people, of, called }: { card: Marked; project: WorkspaceProject; people: readonly Person[]; of: Protect; called: (slug: string) => string }) {
  const cost = useCost(card, project, people);
  const [too, take] = useState(false);
  return (
    <div className="tw-sure tw-protect" role="group" aria-label={`Protect ${card.name}`}>
      <CostOf cost={cost} kind={card.kind} project={project.id} called={called} first={onlyAdmins(card.kind)} too={too} take={take} />
      <button type="button" className="tw-small" onClick={() => of.ask()} autoFocus>
        Cancel
      </button>
      <button type="button" className="tw-small tw-solid" disabled={!cost.heard && !cost.failed} aria-disabled={of.busy || undefined} onClick={() => !of.busy && void of.protect(card, too ? cost.heard!.branches.map((b) => b.id) : [])}>
        {of.busy ? "Protecting…" : "Protect"}
      </button>
    </div>
  );
}

/** More than this fold away: what's open to somebody new is what they came to see. */
const FOLD = 4;
/** What stands open to a developer in the project, card by card, and closing it before they're in. */
export function OpenToThem({ cards, of, asks, ...rest }: { cards: readonly Marked[]; project: WorkspaceProject; people: readonly Person[]; /** Whether a role for a while can be asked for here. */ asks: boolean; of: Protect; called: (slug: string) => string }) {
  const [all, setAll] = useState(false);
  const shut = cards.filter((c) => of.is(c.key) && !of.here(c.key));
  const open = cards.filter((c) => !shut.includes(c));
  return (
    <>
      {open.length > 0 && (
        <ul className="tw-open" aria-label="Open to them">
          {(all ? open : open.slice(0, FOLD)).map((c) =>
            of.asking?.key === c.key ? (
              <li key={c.key} data-asking="">
                <strong>{c.name}</strong>
                <Question card={of.asking} of={of} {...rest} />
                {of.wrong?.key === c.key && <p role="alert" className="tw-wrong">{of.wrong.says}</p>}
              </li>
            ) : (
              <li key={c.key}>
                <span>
                  <strong>{c.name}</strong>
                  <small role={of.here(c.key) ? "status" : undefined}>{of.here(c.key) ? asks ? "Protected now. Developers can ask to be let in" : "Protected now. Only admins change it" : of.is(c.key) === undefined ? "Open to them unless it's protected" : "They can open and change it"}</small>
                  {of.is(c.key) === false && of.may(c.key) === false && <Others card={c} />}
                </span>
                {of.here(c.key) ? (
                  <button key="undo" type="button" className="tw-small" disabled={of.busy} autoFocus={of.last === c.key} onClick={() => void of.undo(c)}>
                    Undo
                  </button>
                ) : (
                  of.is(c.key) === false &&
                  of.may(c.key) && (
                    <button key="protect" type="button" className="tw-small" aria-label={`Protect ${c.name}`} disabled={of.busy} autoFocus={of.last === c.key} onClick={() => of.ask(c)}>
                      Protect
                    </button>
                  )
                )}
                {of.wrong?.key === c.key && <p role="alert" className="tw-wrong">{of.wrong.says}</p>}
              </li>
            ),
          )}
          {open.length > FOLD && !all && (
            <li>
              <button type="button" className="tw-link" onClick={() => setAll(true)}>
                Show {open.length - FOLD} more
              </button>
            </li>
          )}
        </ul>
      )}
      {shut.length > 0 && <p className="tw-fine">{list(shut.map((c) => c.name))}: protected, so only admins change {shut.length === 1 ? "it" : "them"}</p>}
    </>
  );
}
