import { FinderButton } from "@/components/repo/finder";
import { NewChange } from "@/components/repo/repo-header";
import type { Repo } from "@/lib/code-api";
import { canManageOwner, canManageRepo, canWrite } from "@/lib/code-perms";
import { useViewer } from "@/lib/viewer";
import { Clone } from "./clone";

/** What whoever looks may do with a repository. Its own people decide, whatever somebody is in this project. */
export function useMine(repo: Repo | undefined) {
  const viewer = useViewer();
  const info = viewer.status === "signed_in" ? viewer.info : null;
  const writes = !!repo && !!info && canWrite(info, repo);
  return { info, writes, manages: writes && canManageRepo(info, repo) };
}

/** At the end of the top row on every page of a repository: search it, open a pull request, clone it. */
export function Tools({ repo }: { repo: Repo }) {
  const { info, writes, manages } = useMine(repo);
  return (
    <>
      <FinderButton inside />
      {writes && <NewChange repo={repo} inside />}
      <Clone repo={repo} info={info} manages={manages && canManageOwner(info, repo.owner)} />
    </>
  );
}
