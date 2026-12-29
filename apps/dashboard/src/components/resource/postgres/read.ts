import { useRef } from "react";
import { useKnown } from "@/lib/known";
import { api, type Branch, type BranchHistory } from "@/lib/roll-api";
import { useOpenCard } from "../open";
import type { Tables } from "../sql/host";
import { useWoken } from "../sql/read";
import { branchPath, useDb } from "./data";
import { sleeping } from "./run";
import { tablesOf } from "./tables";

/** The compute SQL runs on, and whether it would have to wake for it. One that's on its way up can't be asked yet either. */
export function useCompute(of?: Branch) {
  const page = useDb();
  const branch = of ?? page.branch;
  const { project } = useOpenCard();
  const e = branch.endpoint;
  return { id: e?.id, asleep: !!e && e.state !== "running", person: !!project.role };
}
/**
 * What the page asks of the branch's compute by itself, while that's awake or where asking doesn't wake it (`kept`):
 * else only what's known already. One that fell asleep since says so, and is shown as asleep from then on.
 * `needsWake`: nobody can say before it's woken.
 */
export function useAsked<T>(what: string | null, read: (endpoint: string) => Promise<T>, { every, of, kept = false }: { every?: number; /** The page's own when left out. */ of?: Branch; /** Known while it sleeps too: asking doesn't wake it. */ kept?: boolean } = {}) {
  const { card } = useOpenCard();
  const { branch: own, slept } = useDb();
  const branch = of ?? own;
  const { id, asleep } = useCompute(of);
  const known = useRef(asleep);
  known.current = asleep;
  const heard = useKnown<T>(id && what !== null ? `${branchPath(card.ref, branch.id)}#${what}` : null, {
    still: asleep && !kept,
    every,
    read: () =>
      read(id!).then(
        (said) => {
          // From before it fell asleep, which wasn't known here yet.
          if (!known.current && (said as { asOf?: number }).asOf !== undefined) slept(branch);
          return said;
        },
        (e) => {
          if (sleeping(e)) slept(branch);
          throw e;
        },
      ),
  });
  useWoken(asleep, kept, heard.again);
  // That's the branch's to say, not an error of what was asked.
  const unknown = sleeping(heard.error);
  return { ...heard, error: unknown ? undefined : heard.error, needsWake: asleep && (!kept || unknown) };
}

/** A branch's tables, kept by the name the table browser has them by (`sql/read.ts`). */
export const tablesAt = async (endpoint: string, name?: string): Promise<Tables> => {
  const { tables, total, as_of } = await api.schema(endpoint, name);
  return { tables: tablesOf(tables), total, asOf: as_of ?? undefined };
};
export const useTables = (of?: Branch) => useAsked<Tables>("tables", tablesAt, { of, kept: true });

/** The moments a branch can go back to. roll's own record: no compute is asked. */
export function useReach(every?: number) {
  const { card } = useOpenCard();
  const { branch } = useDb();
  return useKnown<BranchHistory>(`${branchPath(card.ref, branch.id)}/history`, { every, read: () => api.history(card.ref, branch.id) });
}
