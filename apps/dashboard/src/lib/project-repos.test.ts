import { afterEach, describe, expect, it, vi } from "vitest";
import type { GithubRepo, Repo, RepoInput } from "./code-api";

const repo = (full: string, source: Repo["source"] = "native"): Repo => {
  const [owner, name] = full.split("/") as [string, string];
  return {
    id: `repo_${name}`,
    owner,
    name,
    full_name: full,
    description: null,
    visibility: "private",
    source,
    default_branch: "main",
    head: null,
    head_git: null,
    generation: 0,
    created_at: 1,
    updated_at: 1,
    land_policy: "post_merge",
    required_checks: [],
    clone_url: `https://roll.test/${full}.git`,
    web_url: `https://roll.test/${full}`,
    remote: null,
    github: null,
    import: null,
    languages: {},
    readme: null,
    stats: { merges_today: 0, merges_per_s: 0, queue_depth: 0, changesets: 0, open_changes: 0, open_work: 0, contributors: 0 },
  };
};

/** rolld as far as a project's repositories need it: roll code's repos and the workspace API. */
function fakeRolld() {
  const made: RepoInput[] = [];
  const placed: { ref: string; x: number; y: number }[] = [];
  const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
  const fetch = vi.fn(async (input: string, init?: RequestInit) => {
    const { pathname: path } = new URL(input);
    const method = init?.method ?? "GET";
    const body = init?.body ? JSON.parse(String(init.body)) : undefined;
    if (path === "/v1/info") return json({ version: "t", node: "n", products: ["code"] });
    if (path === "/v1/workspace/projects") return json([{ id: "prj_a", name: "shop", created_at: 1, resources: [] }]);
    const put = path.match(/^\/v1\/workspace\/projects\/prj_a\/resources\/repo\/(.+)$/);
    if (put && method === "PUT") {
      placed.push({ ref: decodeURIComponent(put[1]!), ...body });
      return json({ kind: "repo", ref: decodeURIComponent(put[1]!), ...body, added_at: 2 });
    }
    if (path === "/v1/code/repos" && method === "POST") {
      made.push(body);
      return json(repo(`${body.owner}/${body.name}`, body.source === "native" ? "native" : "github"), 201);
    }
    if (path === "/v1/code/repos") return json([]);
    if (path === "/v1/code/repos/ada/site") return json(repo("ada/site", "github"));
    return json({ error: "not here" }, 404);
  });
  return { fetch, made, placed };
}

const onGithub = (name: string, connected: string | null = null): GithubRepo => ({ owner: "acme", name, full_name: `acme/${name}`, private: true, default_branch: "trunk", connected_repo: connected });

afterEach(() => {
  vi.unstubAllGlobals();
  vi.resetModules();
});

describe("a repository picked for a project", () => {
  it("is connected from GitHub under the owner, or found when roll mirrors it already, and put on the project's canvas", async () => {
    const rolld = fakeRolld();
    vi.stubGlobal("fetch", rolld.fetch);
    const { loadWorkspace, workspaceState } = await import("./workspace-store");
    const { addRepo } = await import("./project-repos");
    await loadWorkspace();

    await addRepo("prj_a", { type: "github", installation: 7, repo: onGithub("web") }, "ada", { x: 48, y: 48 });
    await addRepo("prj_a", { type: "github", installation: 7, repo: onGithub("site", "ada/site") }, "ada", { x: 312, y: 48 });

    // Only the one roll didn't have was made: GitHub's branch and privacy, under the chosen owner.
    expect(rolld.made).toEqual([
      { owner: "ada", name: "web", default_branch: "trunk", visibility: "private", source: { github: { installation_id: 7, owner: "acme", repo: "web" } } },
    ]);
    expect(rolld.placed).toEqual([
      { ref: "ada/web", x: 48, y: 48 },
      { ref: "ada/site", x: 312, y: 48 },
    ]);
    const s = workspaceState();
    expect(s.projects[0]!.resources.map((r) => `${r.kind}:${r.ref}`)).toEqual(["repo:ada/web", "repo:ada/site"]);
    // Its card can draw at once: the view is in the inventory before the next poll.
    expect(s.inventory.get("repo:ada/web")?.href).toBe("/dashboard/code/ada/web");
  });
});
