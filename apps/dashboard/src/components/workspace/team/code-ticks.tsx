import { useState } from "react";
import { useKnown } from "@/lib/known";
import { inviteReposPath, type InvitableRepo, type InviteRepo, type Production } from "@/lib/workspace-api";
import { list, repoName } from "./words";

/** Somebody else has to say yes before a landing is live, or nothing follows the repository. */
const quiet = (p: Production) => p.state === "nowhere" || p.state === "asks_first";
/** More than this fold away. */
const FOLD = 3;

/**
 * The repositories an invite here can open (docs/members.md, "The code with an invite"): those on the canvas that whoever
 * invites manages. A tick starts set where a landing doesn't go to Production by itself, and stays as somebody set it by hand.
 * `wished`: the ones a link names; it ticks no other, and none that starts unticked, since anybody can write a link.
 */
export function useCodeTicks(project: string, on: boolean, wished?: readonly string[]) {
  const { value, error, again } = useKnown<{ repos: InvitableRepo[] }>(on ? inviteReposPath(project) : null);
  const [wish, setWish] = useState(wished);
  const [by, setBy] = useState<Readonly<Record<string, boolean>>>({});
  const repos = (on ? (value?.repos ?? []) : []).map((r) => {
    // Not heard again: what it was before may not be so now.
    const production: Production = error ? { state: "unknown", branches: [] } : r.production;
    return { ref: r.ref, production, ticked: by[r.ref] ?? (quiet(production) && (!wish || wish.includes(r.ref))) };
  });
  return {
    repos,
    tick: (ref: string, to: boolean) => setBy((was) => ({ ...was, [ref]: to })),
    /** Somebody else is invited now: what was ticked for the last one isn't for them, and Production is asked about again. */
    fresh: () => (setBy({}), setWish(undefined), void again()),
    /** What goes with the invite. */
    chosen: (): InviteRepo[] => repos.filter((r) => r.ticked).map((r) => ({ ref: r.ref, permission: "write" })),
  };
}
export type Code = ReturnType<typeof useCodeTicks>;

const beside = ({ state, branches }: Production) => (state === "straight" ? `What lands on ${list(branches)} goes to Production.` : state === "unknown" ? "Couldn't check whether this goes to Production." : "");

export function CodeTicks({ of }: { of: Code }) {
  const [all, setAll] = useState(false);
  const more = all ? [] : of.repos.slice(FOLD);
  if (!of.repos.length) return null;
  const names = of.repos.map((r) => repoName(r.ref));
  return (
    <div role="group" aria-label="The code" className="tw-made tw-code">
      {(all ? of.repos : of.repos.slice(0, FOLD)).map((r, i) => (
        <label key={r.ref} title={r.ref}>
          <input type="checkbox" checked={r.ticked} onChange={(e) => of.tick(r.ref, e.target.checked)} />
          <span>Can push to {names.indexOf(names[i]) === names.lastIndexOf(names[i]) ? names[i] : r.ref}</span>
          <small>{beside(r.production)}</small>
        </label>
      ))}
      {more.length > 0 && (
        <button type="button" className="tw-link" onClick={() => setAll(true)}>
          {more.length} more{more.some((r) => r.ticked) && `, ${more.every((r) => r.ticked) ? "" : `${more.filter((r) => r.ticked).length} `}ticked too`}
        </button>
      )}
    </div>
  );
}
