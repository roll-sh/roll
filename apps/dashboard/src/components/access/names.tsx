import { Fragment, useEffect, useMemo, useState } from "react";
import { namesIn } from "@/lib/access-about";
import { accessApi, type Approval, type AuditEvent, type Me } from "@/lib/access-api";
import { rowSaid, type Names, type Part, type Said } from "@/lib/access-words";
import { useKnown } from "@/lib/known";
import { useWorkspace } from "@/lib/workspace-store";
import { Link } from "../link";

export interface Person {
  id: string;
  name: string;
  /** What finds them: their handle, name and address. */
  names: string[];
}

let people: Promise<Person[]> | null = null;
/** Everyone, asked once. Only an admin gets the list: to others an id stays one. */
const everyone = () =>
  (people ??= import("@/lib/accounts-api")
    .then(({ accountsApi }) => accountsApi.users())
    .then((l) => l.map((u) => ({ id: u.id, name: u.handle ?? u.name ?? u.email ?? u.id, names: [u.handle, u.name, u.email].filter((n): n is string => !!n) })))
    .catch(() => {
      people = null;
      return [];
    }));

/** Everyone's name, once something on the page needs one: for who isn't an admin, their own. */
export function usePeople(needed = true): Person[] {
  const [list, setList] = useState<Person[]>([]);
  const { value: me } = useKnown<Me>("/v1/access", { read: accessApi.me });
  useEffect(() => {
    let on = true;
    if (needed) void everyone().then((l) => on && setList(l));
    return () => void (on = false);
  }, [needed]);
  const own = me && "user" in me ? me.user : undefined;
  return useMemo(() => (own && !list.some((p) => p.id === own.id) ? [...list, { id: own.id, name: own.handle, names: [own.handle] }] : list), [list, own?.id, own?.handle]);
}

/** The names a sentence about access uses: the cards' on the canvases, the projects', people's, and how the newest asks ended. */
export function useNames(people: Person[], approvals: Approval[] = []): Names {
  const ws = useWorkspace();
  return useMemo(() => {
    const persons = new Map(people.map((p) => [p.id, p.name]));
    const asks = new Map(approvals.map((a) => [a.id, a]));
    return {
      ...namesIn(ws),
      person: (id) => persons.get(id),
      approval: (id) => asks.get(id),
    };
  }, [ws.projects, ws.inventory, people, approvals]);
}

const TONE = { danger: "text-danger", accent: "text-accent" };

/** Pieces of a sentence, the names standing out from the words. `href`: what they open. */
export const Parts = ({ of, href, onOpen }: { of: Part[]; href?: string; onOpen?: () => void }) =>
  of.map((p, i) =>
    typeof p === "string" ? (
      <Fragment key={i}>{p}</Fragment>
    ) : href ? (
      <Link key={i} href={href} onClick={onOpen} className="font-medium text-fg underline decoration-line-3 underline-offset-2 hover:decoration-fg">
        {p.name}
      </Link>
    ) : (
      <span key={i} className="font-medium text-fg">
        {p.name}
      </span>
    ),
  );

/** One row of the log as a sentence. */
export const Sentence = ({ e, names }: { e: AuditEvent; names: Names }) => <Saying {...rowSaid(e, names)} />;

/** A sentence and how it ended: only a refusal is red, only a wait is blue. */
export function Saying({ parts, end }: Said) {
  return (
    <>
      <Parts of={parts} />
      {end && (
        <>
          {". "}
          <span className={end.tone && TONE[end.tone]}>{end.text}</span>
        </>
      )}
    </>
  );
}
