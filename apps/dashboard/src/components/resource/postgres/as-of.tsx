import { useOpenCard } from "../open";
import { momentAt } from "../trace";
import { useDb } from "./data";
import { useCompute } from "./read";

/** Under what was read before the branch fell asleep: when that was, and what wakes it to read it anew. */
export function AsOf({ at, children }: { /** Unix seconds. */ at?: number; /** "This is its advice". */ children: string }) {
  const { branch, doing, wake } = useDb();
  const { can } = useOpenCard();
  const { asleep } = useCompute();
  if (!asleep || at === undefined) return null;
  const now = doing[branch.id];
  const wakes = !!now?.says || branch.endpoint?.state === "starting";
  return (
    <p className="pg-asof">
      {`${branch.name} is asleep. ${children} as of ${momentAt(at)}. `}
      {can.change && (
        <button className="pg-follow" disabled={wakes} title={now?.failed} onClick={() => void wake(branch)}>
          {wakes ? "Waking" : now?.failed ? "Couldn't wake it. Try again" : "Wake it to read again"}
        </button>
      )}
    </p>
  );
}
