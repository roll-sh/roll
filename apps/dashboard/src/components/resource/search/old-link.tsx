import { useLayoutEffect, useState, type ReactNode } from "react";
import { useRouter } from "@tanstack/react-router";
import { SearchClusterLoading } from "@/components/search/cluster";
import { putDraft } from "@/lib/drafts";
import { searchApi, type SavedSearch } from "@/lib/search-api";
import { fromSpec, hashLive, hashSaved, MODES } from "@/lib/search-discover";
import { loadWorkspace, workspaceState } from "@/lib/workspace-store";
import { opensPage } from "../page";
import { viewIn } from "./came";
import { homeOf, hrefNow } from "./old-links";

/**
 * The address a cluster's page had before. It leads to the same place on the project's page, also with what a link
 * to Discover looks for: that's filled in there, and read when somebody says so. A cluster in no project has only
 * this page. While both are there (development), only a link with a view in it leads on, so the old page still opens.
 */
export function OldLink({ id, children }: { id: string; children: ReactNode }) {
  const router = useRouter();
  const [leaving, leave] = useState(false);
  useLayoutEffect(() => {
    const { hash } = window.location;
    if (!opensPage("search") || (import.meta.env.DEV && !hash.startsWith("#discover?"))) return;
    let here = true;
    leave(true);
    void (async () => {
      const [clusters] = await Promise.all([searchApi.list(), loadWorkspace()]);
      const home = homeOf(id, clusters, workspaceState().projects);
      if (!home) return here && leave(false);
      const { cluster: c } = home;
      const named = hashSaved(hash);
      // Gone, or not for this person: what the link itself says still opens.
      const saved: SavedSearch | undefined = named ? await searchApi.savedSearch(c.id, named.id).catch(() => undefined) : undefined;
      if (!here) return;
      const modes = MODES[c.flavor === "opensearch" ? "opensearch" : "elasticsearch"].map((m) => m.value);
      const view = viewIn(hash, c.flavor) ?? (saved && fromSpec(saved.search, modes));
      if (view) {
        putDraft("discover:" + c.id, view);
        putDraft("discover-saved:" + c.id, saved);
        putDraft("discover-live:" + c.id, hashLive(hash));
      }
      void router.navigate({ href: hrefNow(hash, home), replace: true });
    })().catch(() => here && leave(false));
    return () => {
      here = false;
    };
  }, [id, router]);
  return leaving ? <SearchClusterLoading /> : children;
}
