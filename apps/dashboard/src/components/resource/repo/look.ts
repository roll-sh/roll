import type { CiView, Queue, Repo } from "@/lib/code-api";
import type { Look } from "@/lib/look";
import { callQuiet } from "@/lib/roll-api";
import { brokenIn, pathOf } from "./data";
import { headOf, mainIs, type Broken } from "./landings";

type Known = { repo: Repo; broken?: readonly Broken[]; queue?: Queue; ci?: CiView };
/** How its default branch does, as far as anything says. */
export function branchIs({ repo, broken, queue, ci }: Known) {
  const head = headOf(repo);
  return mainIs(head, broken, queue && queue.last_green === head ? [head] : (ci?.checks ?? []).filter((c) => c.last_main_pass || c.failures).map((c) => c.last_main_pass));
}
/** Nothing: it's there, and no check has said anything of what's on its default branch now. */
export function lookOf(known: Known): Look | undefined {
  const { repo } = known;
  const importing = repo.import && repo.import.state !== "done" ? repo.import.state : undefined;
  if (importing) return importing === "importing" ? { says: "Importing", tone: "busy" } : { says: "Import stopped", tone: "bad" };
  if (!repo.head) return { says: "Empty", tone: "quiet" };
  const is = branchIs(known);
  return is && { says: `${repo.default_branch} is ${is}`, tone: is === "red" ? "bad" : "good" };
}

/** For its card. What's broken is one read, and only when nothing is does it take the rest to say that all is well. */
export async function read(ref: string) {
  const [repo, broken] = await Promise.all([callQuiet<Repo>(pathOf(ref)), brokenIn(ref)]);
  if (broken.length || !headOf(repo)) return lookOf({ repo, broken });
  const queue = repo.land_policy === "queue" ? await callQuiet<Queue>(`${pathOf(ref)}/queue`) : undefined;
  if (queue && queue.last_green === repo.head) return lookOf({ repo, broken, queue });
  return lookOf({ repo, broken, queue, ci: await callQuiet<CiView>(`${pathOf(ref)}/ci`) });
}
