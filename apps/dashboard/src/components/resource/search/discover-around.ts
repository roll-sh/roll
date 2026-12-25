import { useCallback, useEffect, useRef, useState } from "react";
import { anchorBody, CONTEXT_STEP, surroundingBody, type DiscoverFilter } from "@/lib/search-discover";
import { why } from "./data";
import { searchHits, type Found } from "./discover";

export type Side = "newer" | "older";
type Around = { anchor: Found; newer: Found[]; older: Found[]; /** Which way there's nothing further. */ done: readonly Side[] };

/** What came just before and after one document, whatever was searched for. The filters still hold. */
export function useAround(cluster: string, view: string, time: string | null | undefined, filters: DiscoverFilter[], nanos: boolean) {
  const [around, set] = useState<Around>();
  const [busy, work] = useState(false);
  const [wrong, say] = useState("");
  const turn = useRef(0);
  const side = useCallback((way: Side, from: Found) => searchHits(cluster, view, surroundingBody({ filters }, time!, from.sortText!, way, CONTEXT_STEP, nanos)).then((r) => r.hits), [cluster, view, filters, time, nanos]);
  const run = async (act: (current: () => boolean) => Promise<void>) => {
    const mine = ++turn.current;
    work(true);
    say("");
    try {
      await act(() => mine === turn.current);
    } catch (e) {
      if (mine === turn.current) say(why(e));
    }
    if (mine === turn.current) work(false);
  };
  const close = useCallback(() => {
    turn.current++;
    set(undefined);
    say("");
    work(false);
  }, []);
  useEffect(() => close, [side, close]);
  return {
    around,
    busy,
    wrong,
    close,
    look: (hit: Found) =>
      run(async (current) => {
        const [anchor] = (await searchHits(cluster, hit._index, anchorBody(time!, hit._id, nanos))).hits;
        if (!anchor?.sortText || anchor.fields?.[time!]?.[0] == null) throw new Error("It's gone, or doesn't say when it was.");
        const [newer, older] = await Promise.all([side("newer", anchor), side("older", anchor)]);
        if (current()) set({ anchor, newer, older, done: [newer.length < CONTEXT_STEP && "newer", older.length < CONTEXT_STEP && "older"].filter((s): s is Side => !!s) });
      }),
    more: (way: Side) =>
      run(async (current) => {
        const got = await side(way, around![way].at(-1) ?? around!.anchor);
        if (current()) set({ ...around!, [way]: [...around![way], ...got], done: got.length < CONTEXT_STEP ? [...around!.done, way] : around!.done });
      }),
  };
}
