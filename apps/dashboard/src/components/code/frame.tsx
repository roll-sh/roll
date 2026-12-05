import { HorizonMark } from "@roll/brand";
import { ArrowLeft } from "lucide-react";
import { useCallback, useContext, useEffect, useState, type ReactNode } from "react";
import { Link } from "@/components/link";
import { codeApi, type CodeInfo, type Repo } from "@/lib/code-api";
import { useWorkspace } from "@/lib/workspace-store";
import { ProjectIcon } from "../workspace/project-icon";
import { CodeShell, InPublicFrame } from "./shell";
import { useShownOwner } from "../agents/use-connection";
import { btn, Connecting, EmptyPanel, Offline } from "../ui";
import { POLL_MS } from "./shared";

/** Frame shared by the repo and change pages: polling the repo, crumbs, offline and not-found states. */

/** Poll the repo (`owner/name`); `missing` once the control plane answers but the repo isn't there. */
export function useRepo(fullName: string) {
  const [repo, setRepo] = useState<Repo | null>(null);
  const [info, setInfo] = useState<CodeInfo | null>(null);
  const [offline, setOffline] = useState(false);
  const [missing, setMissing] = useState(false);

  const refresh = useCallback(async () => {
    const [i, r] = await Promise.allSettled([codeApi.info(), codeApi.repo(fullName)]);
    if (i.status === "rejected") {
      setOffline(true);
      return;
    }
    setOffline(false);
    setInfo(i.value);
    if (r.status === "fulfilled") {
      setRepo(r.value);
      setMissing(false);
    } else setMissing(true);
  }, [fullName]);

  useEffect(() => {
    let alive = true;
    let timer: ReturnType<typeof setTimeout>;
    const loop = async () => {
      await refresh();
      if (alive) timer = setTimeout(loop, POLL_MS);
    };
    loop();
    return () => {
      alive = false;
      clearTimeout(timer);
    };
  }, [refresh]);

  return { repo, info, offline, missing, refresh };
}

/** Placeholder while the route's params resolve. */
export function CodeLoading() {
  return (
    <CodeShell crumb="Repositories">
      <Connecting />
    </CodeShell>
  );
}

/** Not found / offline / connecting frames shared by the repo and change pages. */
export function RepoGate({
  id,
  crumb,
  offline,
  missing,
  ready,
  children,
}: {
  id: string;
  crumb: ReactNode;
  offline: boolean;
  missing: boolean;
  ready: boolean;
  children: () => ReactNode;
}) {
  const frame = useContext(InPublicFrame);
  // Once it has loaded, the page keeps its data while rolld is away (the shell says so).
  if (offline && !ready) {
    return (
      <CodeShell crumb={crumb}>
        <Offline />
      </CodeShell>
    );
  }
  if (missing) {
    return (
      <CodeShell crumb={crumb}>
        <EmptyPanel>
          <HorizonMark state="sleep" size={40} />
          <h2 className="text-[15px] font-medium">No repository {id}</h2>
          <p className="max-w-md text-[13px] text-muted">It may have been deleted, or the link is wrong.</p>
          <Link href="/dashboard/code" className={btn}>
            <ArrowLeft className="size-3.5" /> All repositories
          </Link>
        </EmptyPanel>
      </CodeShell>
    );
  }
  if (!ready) {
    if (frame?.loading) return <>{frame.loading}</>;
    return (
      <CodeShell crumb={crumb}>
        <Connecting />
      </CodeShell>
    );
  }
  return <>{children()}</>;
}

/**
 * Where a repository's page is: under its project (`project / repo [/ rest]`, the way back to the
 * canvas it's on), or, in no project, under the list of them (`Repositories / owner / repo`).
 * Each part is linked; the owner only when the shell's crumb doesn't start with it.
 */
export function repoCrumb(fullName: string, rest?: ReactNode) {
  return <RepoCrumb fullName={fullName} rest={rest} />;
}

function RepoCrumb({ fullName, rest }: { fullName: string; rest?: ReactNode }) {
  const [owner, name] = fullName.split("/");
  const ws = useWorkspace();
  const project = ws.projects.find((p) => p.resources.some((r) => r.kind === "repo" && r.ref === fullName));
  return (
    <>
      {project ? (
        <>
          <Link href={`/dashboard/projects/${project.id}`} className="inline-flex items-center gap-1.5 align-bottom text-muted hover:text-fg">
            <ProjectIcon project={project} className="size-4" />
            {project.name}
          </Link>{" "}
          <span className="text-subtle">/</span>{" "}
        </>
      ) : (
        <>
          <Link href="/dashboard/code" className="text-muted hover:text-fg">
            Repositories
          </Link>{" "}
          <span className="text-subtle">/</span> <OwnerCrumb owner={owner} />
        </>
      )}
      {rest ? (
        <>
          <Link href={`/${fullName}`} className="text-muted hover:text-fg">
            {name}
          </Link>{" "}
          <span className="text-subtle">/</span> {rest}
        </>
      ) : (
        name
      )}
    </>
  );
}

/** The repository's owner in its crumb: left out when the shell's crumb already starts with it ("ada / code / ada / …"). */
function OwnerCrumb({ owner }: { owner: string }) {
  const shown = useShownOwner();
  if (shown?.owner === owner) return null;
  return (
    <>
      <Link href={`/${owner}`} className="text-muted hover:text-fg">
        {owner}
      </Link>{" "}
      <span className="text-subtle">/</span>{" "}
    </>
  );
}
