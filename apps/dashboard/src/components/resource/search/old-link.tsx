import { useLayoutEffect, useMemo } from "react";
import { useRouter } from "@tanstack/react-router";
import { AppShell } from "@/components/app-shell";
import { SkeletonCrumb } from "@/components/loading";
import { useMarkBusy } from "@/components/mark-state";
import { searchApi } from "@/lib/search-api";
import { loadWorkspace, workspaceState } from "@/lib/workspace-store";
import { Address } from "../address";
import { Coming } from "../coming";
import { aloneNow, homeOf, hrefNow, named } from "./old-links";

/**
 * The address a cluster's page had before. It leads to the same place on the project's page, also with what a link
 * to Discover looks for: that's filled in there, and read when somebody says so. A cluster in no project opens by itself.
 */
export function OldLink({ id }: { id: string }) {
  const router = useRouter();
  const address = useMemo(() => new Address(router, "search:" + id), [router, id]);
  useMarkBusy(true);
  useLayoutEffect(() => {
    const { hash } = window.location;
    let here = true;
    void Promise.all([searchApi.list(), loadWorkspace()])
      .then(([clusters]) => {
        const home = homeOf(id, clusters, workspaceState().projects);
        return home ? hrefNow(hash, home) : aloneNow(hash, named(id, clusters)?.id ?? id);
      })
      // The page of one card alone says what couldn't be read.
      .catch(() => aloneNow(hash, id))
      .then((href) => {
        if (here) void router.navigate({ href, replace: true });
      });
    return () => {
      here = false;
    };
  }, [id, router]);
  return (
    <AppShell bleed crumb={<SkeletonCrumb />}>
      <Coming address={address} id="" />
    </AppShell>
  );
}
