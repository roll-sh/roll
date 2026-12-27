import { useMemo } from "react";
import { About, HomeFiles, LatestRelease, RepoLanguages } from "@/components/repo/home";
import { RepoPackages } from "@/components/repo/packages";
import { StarButton } from "@/components/repo/star";
import { TableSkeleton } from "@/components/repo/table-skeleton";
import { WatchButton } from "@/components/repo/watch";
import type { Repo } from "@/lib/code-api";
import { useOpenCard } from "../open";
import { Failed } from "../states";
import { Agents } from "./agents";
import { useHome, type App, type Deploy, type Repository } from "./data";
import { laneOf, landingsOf } from "./landings";
import { Pulls, Trouble, useNow } from "./overview";

const quiet = "flex h-7 shrink-0 items-center gap-1.5 rounded-lg border border-line-2 px-2.5 text-[12.5px] font-medium tracking-[-0.01em] transition-colors duration-150 hover:bg-panel-2";

type Props = { repo: Repo; all: Repository; apps: readonly App[] | undefined; deploys: ReadonlyMap<string, readonly Deploy[]>; writes: boolean };
/** The repository as everybody sees it, its files and README, and beside them what whoever works on it does here: what's open to land, and its agents. */
export function Home({ repo, all, apps, deploys, writes }: Props) {
  const { card } = useOpenCard();
  const now = useNow();
  const home = useHome(card.ref, repo);
  const landings = useMemo(() => landingsOf(all.log.value ?? [], all.landed.value ?? []), [all.log.value, all.landed.value]);
  const lanes = useMemo(() => (apps ?? []).map((a) => laneOf(a, deploys.get(a.id), landings)), [apps, deploys, landings]);
  const { dir, release } = home.value ?? {};
  return (
    <div className="rr rr-home" data-repo-page="inside">
      <Trouble repo={repo} all={all} landings={landings} lanes={lanes} writes={writes} now={now} />
      <div className="rr-split">
        {dir ? (
          <HomeFiles repo={repo} dir={dir} />
        ) : home.error || home.value ? (
          <Failed what="its files" error={home.error ?? new Error("They aren't there.")} again={home.again} />
        ) : (
          <div aria-busy="true" className="space-y-4">
            <div className="h-8" />
            <TableSkeleton rows={9} />
          </div>
        )}
        <aside>
          <Pulls repo={repo} all={all} writes={writes} now={now} />
          <Agents names={[repo.full_name, card.ref]} main={repo.default_branch} writes={writes} />
          <About repo={repo}>
            <div className="mt-4 flex flex-wrap gap-2">
              <WatchButton repo={repo} className={quiet} />
              <StarButton repo={repo} />
            </div>
          </About>
          {home.value && <LatestRelease repo={repo} release={release ?? null} now={now} />}
          <RepoPackages repo={repo} />
          <RepoLanguages repo={repo} />
        </aside>
      </div>
    </div>
  );
}
