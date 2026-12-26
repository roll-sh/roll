import { useKnown } from "@/lib/known";
import { api, type BranchHistory } from "@/lib/roll-api";
import { useOpenCard } from "../open";
import { branchPath, useDb } from "./data";
import { sleeping } from "./run";

/** The compute SQL runs on, and whether it would have to wake for it. One that's on its way up can't be asked yet either. */
export function useCompute() {
  const { branch } = useDb();
  const { project } = useOpenCard();
  const e = branch.endpoint;
  return { id: e?.id, asleep: !!e && e.state !== "running", person: !!project.role };
}
/**
 * What the page asks of the branch's compute by itself, while that's awake: until then, only what's known already.
 * One that fell asleep since says so, and is shown as asleep from then on.
 */
export function useAsked<T>(what: string | null, read: (endpoint: string) => Promise<T>, every?: number) {
  const { card } = useOpenCard();
  const { branch, slept } = useDb();
  const { id, asleep } = useCompute();
  const heard = useKnown<T>(id && what !== null ? `${branchPath(card.ref, branch.id)}#${what}` : null, {
    still: asleep,
    every,
    read: () =>
      read(id!).catch((e) => {
        if (sleeping(e)) slept(branch);
        throw e;
      }),
  });
  // That's the branch's to say, not an error of what was asked.
  return sleeping(heard.error) ? { ...heard, error: undefined } : heard;
}

/** The moments a branch can go back to. roll's own record: no compute is asked. */
export function useReach(every?: number) {
  const { card } = useOpenCard();
  const { branch } = useDb();
  return useKnown<BranchHistory>(`${branchPath(card.ref, branch.id)}/history`, { every, read: () => api.history(card.ref, branch.id) });
}
