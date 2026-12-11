/** The add-project dialog's repos by owner (`AgentsServices.repoGroups`), loaded with that list. */

import type { RepoGroup } from "./agents-services";
import type { Repo } from "./code-api";
import { orgsApi, type Org } from "./orgs-api";

/**
 * The repos `owner`'s machines clone, by owner: the owner's own, then every org of `orgList`
 * (the viewer's, or every one for the operator) that isn't the owner, each with what the viewer
 * reads of it. An org that keeps its repos to its own machines is listed with why, not its repos;
 * one whose repos can't be read is left out.
 */
export async function repoGroups(owner: string, list: (owner: string) => Promise<Repo[]>, orgList: () => Promise<Pick<Org, "name" | "member_machines">[]> = orgsApi.list): Promise<RepoGroup[]> {
  const recent = (rs: Repo[], o: string) => rs.filter((r) => r.owner === o).sort((a, b) => b.updated_at - a.updated_at);
  const [own, others] = await Promise.all([list(owner), orgList().catch(() => [])]);
  const theirs = others.filter((o) => o.name !== owner).sort((a, b) => a.name.localeCompare(b.name));
  const groups = await Promise.all(
    theirs.map(async (o): Promise<RepoGroup | null> => {
      if (o.member_machines === false) return { owner: o.name, org: true, repos: [], closed: `${o.name} keeps its repos to its own machines.` };
      const rs = await list(o.name).catch(() => null);
      return rs && rs.length ? { owner: o.name, org: true, repos: recent(rs, o.name) } : null;
    }),
  );
  return [{ owner, org: others.some((o) => o.name === owner), repos: recent(own, owner) }, ...groups.filter((g): g is RepoGroup => g !== null)];
}
