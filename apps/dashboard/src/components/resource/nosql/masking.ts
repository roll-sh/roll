import { nosqlApi } from "@/lib/nosql-api";
import { ApiError } from "@/lib/roll-api";

type Masking = Record<string, string>;
/** The same list with one column hidden `as` that, or shown again (null). */
export const withOne = (all: Masking, column: string, as: string | null): Masking => (as === null ? Object.fromEntries(Object.entries(all).filter(([c]) => c !== column)) : { ...all, [column]: as });

/** The last change of each database's list here: the next one waits, or it would send the list without it. */
const turns = new Map<string, Promise<unknown>>();
/**
 * Changes one entry of the hidden columns. The server takes the list whole, so it's read right before: from a copy read
 * earlier, a column somebody else hid since would be shown to everybody again. Answers what the entry was, for the way
 * back, which names what it has to be still (`only`): what somebody made of it since isn't taken back.
 */
export function hideOne(id: string, column: string, as: string | null, only?: string | null): Promise<{ was: string | null; masking: Masking }> {
  const run = async () => {
    for (let left = 3; ; left--) {
      const { masking, masking_version } = await nosqlApi.get(id);
      const was = masking[column] ?? null;
      if (was === as) return { was, masking };
      if (only !== undefined && was !== only) throw new Error(`Somebody changed ${column} since, so it stays as it is now.`);
      try {
        return { was, masking: (await nosqlApi.update(id, { masking: withOne(masking, column, as), masking_version })).masking };
      } catch (e) {
        // Somebody was faster: read again.
        if (left === 1 || !(e instanceof ApiError && e.status === 409)) throw e;
      }
    }
  };
  const mine = (turns.get(id) ?? Promise.resolve()).then(run, run);
  turns.set(id, mine);
  return mine;
}
