import { useEffect, useRef, useState } from "react";
import { GitBranch, GitCommitHorizontal, ListOrdered, RotateCw, Search, Tag, type LucideIcon } from "lucide-react";
import { useRouter } from "@tanstack/react-router";
import { cameFrom } from "@/components/repo/project-back";
import { codeApi, type Repo } from "@/lib/code-api";
import { canManageOwner, canManageRepo, canWrite } from "@/lib/code-perms";
import { formatCount } from "@/lib/format-count";
import { hostName, remoteHost } from "@/lib/hosts";
import { UNCHECKED } from "@/lib/look";
import { useViewer } from "@/lib/viewer";
import { useWorkspace } from "@/lib/workspace-store";
import { usePageAddress } from "../address";
import { ResourcePage } from "../head";
import type { Action, KindPage, PageProps } from "../page";
import { Button, Failed, Heard, Say, Wait } from "../states";
import { Clone, FirstPush } from "./clone";
import { repoAhead, setRepo, useApps, useDeploys, useRepository } from "./data";
import { branchIs, lookOf } from "./look";
import { Overview, spanOf } from "./overview";
import { Settings } from "./settings";
import { whyOf, type Span } from "./words";
import "./repo.css";

/** Its own pages that aren't places in the top row. */
const pages: readonly (readonly [string, string, LucideIcon, string?])[] = [
  ["Queue", "/queue", ListOrdered],
  ["Commits", "/commits", GitCommitHorizontal, "history log"],
  ["Branches", "/branches", GitBranch],
  ["Releases", "/releases", Tag, "tags"],
  ["Search the code", "/search", Search],
];

function Page({ card, project, can }: PageProps) {
  const ref = card.ref;
  const { asked } = usePageAddress();
  const router = useRouter();
  const viewer = useViewer();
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
  // Its code, pull requests and CI are pages of their own, which lead back here.
  useEffect(() => (project.id ? cameFrom(ref, project) : undefined), [ref, project]);
  const known = repo && { repo, broken: all.broken.value, queue: all.queue.value, ci: all.ci.value };
  const is = known && branchIs(known);
  const look = known && lookOf(known);
  const importing = repo?.import && repo.import.state !== "done" ? repo.import.state : undefined;

  // Its own people decide, whatever somebody is in this project.
  const writes = !!repo && can.change && viewer.status === "signed_in" && canWrite(viewer.info, repo);
  const manages = writes && canManageRepo(viewer.info, repo);
  const actions = pages
    .filter(([name]) => name !== "Queue" || repo?.land_policy === "queue")
    .map(([name, path, icon, also]): Action => ({ id: "page:" + name, name, icon, also, run: () => void router.navigate({ href: `/${ref}${path}` }) }));
  return (
    <ResourcePage
      where={repo?.web_url.replace(/^https?:\/\//, "")}
      state={look?.says ?? (known && all.broken.error && !known.broken ? UNCHECKED : undefined)}
      tone={look?.tone ?? "quiet"}
      onState={is ? () => void router.navigate({ href: `/${ref}/ci` }) : undefined}
      actions={actions}
      main={repo && repo.head && !importing && <Clone repo={repo} manages={manages && canManageOwner(viewer.info, repo.owner)} info={viewer.status === "signed_in" ? viewer.info : null} />}
      places={{
        overview: (
          <Heard of={all.repo} what="this repository">
            {(r) =>
              r.import && r.import.state !== "done" ? (
                <Importing at={ref} repo={r} manages={manages} hear={all.repo.again} />
              ) : !r.head ? (
                <FirstPush repo={r} />
              ) : usual.current && all.log.value && all.landed.value ? (
                <Overview repo={r} all={all} apps={apps.value} deploys={deploys} usual={usual.current} is={is} writes={writes} />
              ) : all.log.error ?? all.landed.error ? (
                <Failed what="what landed" error={(all.log.error ?? all.landed.error)!} again={() => Promise.all([all.log.again(), all.landed.again()]).then(() => {})} />
              ) : (
                <Wait />
              )
            }
          </Heard>
        ),
        settings: (
          <Heard of={all.repo} what="its settings">
            {(r) => <Settings repo={r} all={all} builds={runsApps} apps={runsApps && project.id ? apps : undefined} manages={manages} />}
          </Heard>
        ),
      }}
    />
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
