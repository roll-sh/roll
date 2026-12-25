import { useEffect, useState } from "react";
import { putDraft } from "@/lib/drafts";
import { searchApi, type SavedSearch, type SearchCluster } from "@/lib/search-api";
import { fromSpec, hashLive, hashSaved, hashToState, initialState, MODES, type DiscoverState } from "@/lib/search-discover";

/** The view a link to Discover holds. */
export function viewIn(hash: string, flavor: string): DiscoverState | undefined {
  const kind = flavor === "opensearch" ? "opensearch" : "elasticsearch";
  const state = hashToState(hash, initialState(kind), MODES[kind].map((m) => m.value));
  return state.view ? state : undefined;
}

/**
 * What a link to Discover looks for is behind its `#`, which a browser sends to nobody. It's filled in, read when
 * somebody says so, and taken out of the address. True once that's done: at once where there's nothing to do.
 * `meant`: this is the one the link is of. Until its branch is known a page shows what that was made from.
 */
export function useCame(c: SearchCluster, meant = true): boolean {
  const [hash, taken] = useState(() => (window.location.hash.startsWith("#discover?") ? window.location.hash : ""));
  useEffect(() => {
    if (!hash || !meant) return;
    let here = true;
    const named = hashSaved(hash);
    // Gone, or not for this person: what the link itself says still opens.
    const saved: Promise<SavedSearch | undefined> = named ? searchApi.savedSearch(c.id, named.id).catch(() => undefined) : Promise.resolve(undefined);
    void saved.then((saved) => {
      if (!here) return;
      const modes = MODES[c.flavor === "opensearch" ? "opensearch" : "elasticsearch"].map((m) => m.value);
      const view = viewIn(hash, c.flavor) ?? (saved && fromSpec(saved.search, modes));
      if (view) {
        putDraft("discover:" + c.id, view);
        putDraft("discover-saved:" + c.id, saved);
        putDraft("discover-live:" + c.id, hashLive(hash));
      }
      window.history.replaceState(window.history.state, "", window.location.pathname + window.location.search);
      taken("");
    });
    return () => {
      here = false;
    };
  }, [hash, meant, c.id, c.flavor]);
  return !hash || !meant;
}
