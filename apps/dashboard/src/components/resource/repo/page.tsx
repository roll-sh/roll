import { useEffect, useRef, useState } from "react";
import { FileSearch, RotateCw } from "lucide-react";
import { useRouter } from "@tanstack/react-router";
import { RepoKeys } from "@/components/repo/finder";
import { codeApi, type Repo } from "@/lib/code-api";
import { formatCount } from "@/lib/format-count";
import { hostName, remoteHost } from "@/lib/hosts";
import { UNCHECKED } from "@/lib/look";
import { useWorkspace } from "@/lib/workspace-store";
import { usePageAddress } from "../address";
import { ResourcePage } from "../head";
import type { Action, KindPage, PageProps } from "../page";
import { Button, Failed, Heard, Say, Wait } from "../states";
import { FirstPush } from "./clone";
import { repoAhead, setRepo, useApps, useDeploys, useRepository } from "./data";
import { branchIs, lookOf } from "./look";
import { Home } from "./home";
import { headOf } from "./landings";
import { Landings, spanOf } from "./overview";
import { Settings } from "./settings";
import { Tools, useMine } from "./tools";
import { whyOf, type Span } from "./words";
import "./repo.css";

function Page({ card, project, can }: PageProps) {
  const ref = card.ref;
  const { asked } = usePageAddress();
  const router = useRouter();
  const [long, setLong] = useState(false);
  const all = useRepository(ref, long);
  const { status, off } = useWorkspace();
  // A roll without apps isn't asked for them.
  const runsApps = status === "ready" && !off?.has("service");
  const apps = useApps(runsApps && project.id ? project.id : null, ref, all.repo.value?.full_name);
  const deploys = useDeploys(apps.value);

  // Settled once: a landing doesn't change how far back somebody is looking.
  const usual = useRef<Span>(undefined);
  usual.current ??= spanOf(all.log.value, all.landed.value);
  const far = (asked.range ?? usual.current ?? "24h") !== "24h" || !!asked.to;
  if (far && !long) setLong(true);

  const repo = all.repo.value;
  // The frame its own pages stand in, for the first click that leads to one.
  useEffect(() => void import("./frame").catch(() => {}), []);
  const known = repo && { repo, broken: all.broken.value, queue: all.queue.value, ci: all.ci.value };
  const is = known && branchIs(known);
  const look = known && lookOf(known);
  const importing = repo?.import && repo.import.state !== "done" ? repo.import.state : undefined;

  const { writes: may, manages: runs } = useMine(repo);
  const [writes, manages] = [can.change && may, can.change && runs];
  const actions: Action[] = [{ id: "finder", name: "Search files and code", icon: FileSearch, letter: "t", also: "go to file find open", shown: false, run: () => void window.dispatchEvent(new Event("roll:finder")) }];
  const page = (
    <ResourcePage
      sub=""
      state={look?.says ?? (known && all.broken.error && !known.broken ? UNCHECKED : undefined)}
      tone={look?.tone ?? "quiet"}
      onState={is ? () => void router.navigate({ href: `/${ref}/ci` }) : undefined}
      actions={actions}
      main={repo?.head && !importing && <Tools repo={repo} />}
      places={{
        overview: (
          <Heard of={all.repo} what="this repository">
            {(r) =>
              r.import && r.import.state !== "done" ? (
                <Importing at={ref} repo={r} manages={manages} hear={all.repo.again} />
              ) : !r.head ? (
                <FirstPush repo={r} />
              ) : (
                <Home repo={r} all={all} apps={apps.value} deploys={deploys} writes={writes} />
              )
            }
          </Heard>
        ),
        activity: (
          <Heard of={all.repo} what="this repository">
            {(r) =>
              !headOf(r) ? (
                <Say title="Nothing landed yet" />
              ) : usual.current && all.log.value && all.landed.value ? (
                <Landings repo={r} all={all} apps={apps.value} deploys={deploys} usual={usual.current} is={is} writes={writes} />
              ) : all.log.error ?? all.landed.error ? (
                <Failed what="what landed" error={(all.log.error ?? all.landed.error)!} again={() => Promise.all([all.log.again(), all.landed.again()]).then(() => {})} />
              ) : (
                <Wait />
              )
            }
          </Heard>
        ),
        // A page of its own, which only those that land through one have.
        ...(repo?.land_policy === "queue" && { queue: null }),
        settings: (
          <Heard of={all.repo} what="its settings">
            {(r) => <Settings repo={r} all={all} builds={runsApps} apps={runsApps && project.id ? apps : undefined} manages={manages} />}
          </Heard>
        ),
      }}
    />
  );
  // Its keys: `t` finds a file, `/` searches the code.
  return (
    <RepoKeys repo={repo?.full_name ?? ref} defaultRev={repo?.default_branch ?? "main"} inside>
      {page}
    </RepoKeys>
  );
}

/** It comes from another host, and isn't all here yet or stopped on the way. */
function Importing({ at, repo, manages, hear }: { at: string; repo: Repo; manages: boolean; hear: () => Promise<void> }) {
  const [state, set] = useState<{ busy?: boolean; wrong?: string }>({});
  const { state: how, commits, total, error } = repo.import!;
  const from = repo.remote ? remoteHost(repo.remote) : hostName(repo.source);
  if (how === "importing")
    return (
      <Say title={`Importing from ${from}`} action={total ? <progress className="rr-progress" value={commits} max={total} aria-label="Commits imported" /> : undefined}>
        {formatCount(commits)}
        {total ? ` of ${formatCount(total)}` : ""} commits so far. You can close this, it goes on.
      </Say>
    );
  const again = async () => {
    set({ busy: true });
    try {
      const next = await codeApi.retryImport(repo.full_name);
      setRepo(at, () => next);
      set({});
      void hear();
    } catch (e) {
      set({ wrong: whyOf(e) });
    }
  };
  return (
    <Say
      title={`The import from ${from} stopped`}
      action={
        manages && (
          <Button data-main="" disabled={state.busy} onClick={() => void again()}>
            <RotateCw />
            {state.busy ? "Starting…" : "Go on importing"}
          </Button>
        )
      }
    >
      {state.wrong ?? error ?? "No reason was given."} {commits > 0 && `The ${formatCount(commits)} commits that came stay.`}
    </Say>
  );
}

export default { Page, before: repoAhead } satisfies KindPage;
