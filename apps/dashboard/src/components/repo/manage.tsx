import { HorizonMark } from "@roll/brand";
import { useNavigate, useRouter } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { Link } from "@/components/link";
import { codeApi, type CodeInfo, type Repo } from "@/lib/code-api";
import { canChange, useViewer } from "@/lib/viewer";
import { QueueTab } from "../code/queue";
import { SettingsTab } from "../code/repo-settings";
import { useAction, useRepoEvents } from "../code/shared";
import { WorkTab } from "../code/work";
import { Connecting, ErrorNote } from "../ui";

/**
 * The dashboard's repo tabs (the queue, work, settings), on the public pages for the people they're
 * for. Actions refresh the repo frame (`router.invalidate()`: its counts and stats) and bump `tick`,
 * which the tabs refetch on, as repo events do. Loaded with the pages that use them, never in a
 * repo page's first load for a reader.
 */
function useManage(repo: Repo) {
  const router = useRouter();
  const [tick, setTick] = useState(0);
  useRepoEvents(repo.full_name, { onOther: () => setTick((t) => t + 1) });
  const { busy, error, run } = useAction(async () => {
    setTick((t) => t + 1);
    await router.invalidate();
  });
  return { tick, busy, error, run };
}

/** roll code's view of the viewer: the signed-in one's, or the world's (a reader's queue). */
function useInfo(): CodeInfo | null {
  const viewer = useViewer();
  const [anon, setAnon] = useState<CodeInfo | null>(null);
  const anonymous = viewer.status === "anonymous";
  useEffect(() => {
    if (anonymous && !anon) codeApi.info().then(setAnon, () => {});
  }, [anonymous, anon]);
  return viewer.status === "signed_in" ? viewer.info : anonymous ? anon : null;
}

export function QueuePage({ repo }: { repo: Repo }) {
  const info = useInfo();
  const m = useManage(repo);
  if (!info) return <Connecting shape="lines" rows={4} label="Loading the queue…" />;
  return (
    <>
      <ErrorNote error={m.error} />
      <QueueTab repo={repo} info={info} tick={m.tick} busy={m.busy} run={m.run} />
    </>
  );
}

export function WorkManage({ repo }: { repo: Repo }) {
  const m = useManage(repo);
  return (
    <>
      <ErrorNote error={m.error} />
      <WorkTab repo={repo} tick={m.tick} busy={m.busy} run={m.run} />
    </>
  );
}

/** A repo's settings, for the people who may change it; a plain "not here" for anyone else. */
export function SettingsPage({ repo }: { repo: Repo }) {
  const viewer = useViewer();
  const navigate = useNavigate();
  const m = useManage(repo);
  if (viewer.status === "checking" || (viewer.status === "signed_in" && !viewer.info)) return <Connecting shape="lines" rows={6} label="Checking your access…" />;
  if (viewer.status !== "signed_in" || !viewer.info || !canChange(viewer, repo)) {
    return (
      <div className="mx-auto flex max-w-md flex-col items-center py-16 text-center">
        <HorizonMark state="sleep" size={44} />
        <h2 className="mt-6 text-[18px] font-semibold tracking-[-0.03em]">Settings are for the people who run {repo.name}</h2>
        <p className="mt-2 text-[13.5px] text-muted">
          {viewer.status === "signed_in" ? "Your account can read this repository but not change it." : "Sign in with an account that can change this repository."}
        </p>
        {viewer.status !== "signed_in" && (
          <Link href={`/signin?return_to=${encodeURIComponent(`/${repo.full_name}/settings`)}`} className="mt-6 inline-flex h-8 items-center rounded-lg bg-fg px-3 text-[13px] font-medium text-bg transition hover:opacity-85">
            Sign in
          </Link>
        )}
      </div>
    );
  }
  return (
    <>
      <ErrorNote error={m.error} />
      <SettingsTab
        key={repo.id}
        repo={repo}
        info={viewer.info}
        tick={m.tick}
        busy={m.busy}
        run={m.run}
        onRenamed={(full) => navigate({ href: `/${full}/settings`, replace: true })}
        onDeleted={() => navigate({ href: `/${repo.owner}` })}
      />
    </>
  );
}
