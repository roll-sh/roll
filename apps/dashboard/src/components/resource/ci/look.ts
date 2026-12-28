import { CI_RAN, ciLook, ciOf, ciStats, type CiRan } from "@/lib/ci-ran";
import { codeApi, type OwnerRepoActions } from "@/lib/code-api";
import { callQuiet } from "@/lib/roll-api";

/** One answer for every card of a round. */
let last: { at: number; ran: Promise<CiRan> } | undefined;
function ranNow() {
  if (!last || Date.now() - last.at > 5000) last = { at: Date.now(), ran: callQuiet<CiRan>(CI_RAN) };
  return last.ran;
}
/** The repository in what GitHub has of its owner's. */
export const inList = (list: OwnerRepoActions, repo: string) => list.repos.find((r) => r.repo.toLowerCase() === repo.toLowerCase());

/** For its card. GitHub is only asked about a repository nothing has run for yet: whether its pull request waits. */
export async function read(repo: string) {
  const { ran, owner } = ciOf(await ranNow(), repo);
  const actions = ran || !owner ? undefined : inList(await codeApi.ciRepos(owner, repo), repo);
  return { ...(ciLook(ran, actions) ?? { says: owner ? "No workflows on GitHub" : "GitHub isn't connected", tone: "quiet" as const }), stats: ciStats(ran) };
}
