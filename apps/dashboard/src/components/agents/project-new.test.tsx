import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Command, Machine, Reply } from "@/lib/agents-api";
import type { GithubRepoChoice, HostConnection } from "@/lib/code-api";
import type { RepoPick } from "@/lib/project-repos";
import { closeProjectDialog, openProjectDialog, resetProjectDialogs } from "@/lib/agents-project-dialogs";
import { resetAgentsSurface } from "@/lib/agents-surface";
import { ProjectDialogs } from "./project-actions";
import { repoNameProblem } from "./project-new";
import { machine, mirrored, project } from "@/test/agents";
import { agentsHarness, fakeServices, renderAgents, type AgentsHarness } from "@/test/agents-render";
import { api, resetApi } from "@/test/api";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig<typeof import("@/lib/code-api")>()), ...(await import("@/test/api")).apiModule }));

const repos = [
  { owner: "acme", name: "roll", full_name: "acme/roll", description: "keep the code rolling", visibility: "public" as const, updated_at: 2 },
  { owner: "acme", name: "web", full_name: "acme/web", description: null, visibility: "private" as const, updated_at: 1 },
];

const folders = (c: Command): Reply | null =>
  c.type === "fs.list" ? { type: "entries", entries: [{ name: "roll", dir: true, size: 0 }, { name: "site", dir: true, size: 0 }, { name: ".config", dir: true, size: 0 }, { name: "a.txt", dir: false, size: 3 }] } : null;

/** The dialog host, opened on a machine, with the project the daemon makes appearing like the stream would. */
function dialog(opts: { reply?: (c: Command) => Reply; services?: Parameters<typeof fakeServices>[0]; machines?: Machine[]; entities?: NonNullable<Parameters<typeof agentsHarness>[0]>["entities"]; on?: string | null } = {}) {
  const startNew = vi.fn();
  let h: AgentsHarness | null = null;
  h = agentsHarness({
    machines: opts.machines,
    entities: opts.entities,
    reply: (c) => {
      const r = folders(c) ?? opts.reply?.(c) ?? { type: "created", id: "prj_new" };
      if (r.type === "created" && c.type === "project.add") h!.client.enqueue({ type: "entity", ...mirrored("project", project({ id: r.id, name: c.clone?.repo ?? c.path.split("/").at(-1) ?? "x", path: c.path || `/Users/ada/roll/acme/${c.clone?.repo}` }), 50) });
      return r;
    },
    ctx: { startNew, services: fakeServices(opts.services) },
  });
  renderAgents(<ProjectDialogs />, h);
  act(() => openProjectDialog({ kind: "add", machine: opts.on === undefined ? "mch_1" : opts.on }));
  return { h, startNew };
}

// Named by its title: "Add a project", then "Project added".
const sheet = () => screen.getByRole("dialog");

afterEach(() => {
  resetProjectDialogs();
  resetAgentsSurface();
});

describe("adding a project (one dialog)", () => {
  it("adds a folder from the machine, then offers to start an agent there", async () => {
    const { h, startNew } = dialog();
    await userEvent.click(within(sheet()).getByRole("button", { name: "A folder on ada-mbp" }));
    const list = await within(sheet()).findByRole("list", { name: "Folders" });
    // Hidden folders and files stay out; the home folder itself isn't a project.
    expect(within(list).queryByText(".config")).not.toBeInTheDocument();
    expect(within(sheet()).getByRole("button", { name: /^Add / })).toBeDisabled();
    // The folders arrive after the list shows "Listing…": waited for, not assumed (a loaded machine is slower).
    await userEvent.click(await within(list).findByRole("button", { name: "roll" }));
    await userEvent.click(within(sheet()).getByRole("button", { name: "Add roll" }));
    expect(h.command).toHaveBeenCalledWith("mch_1", expect.any(String), { type: "project.add", path: "/Users/ada/roll" });
    const done = await within(sheet()).findByRole("status");
    expect(done).toHaveTextContent("roll");
    expect(done).toHaveTextContent("ada-mbp");
    await userEvent.click(within(sheet()).getByRole("button", { name: "Start an agent" }));
    expect(startNew).toHaveBeenCalledWith("prj_new");
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  });

  it("lists the person's roll projects first, each with its page, and clones the repo picked from one", async () => {
    const projects = vi.fn(async () => [{ id: "prj_app", name: "Acme app", icon: null, repos: ["acme/web", "acme/roll"] }]);
    const { h } = dialog({ services: { repos: vi.fn(async () => [...repos, { ...repos[1], name: "docs", full_name: "acme/docs" }]), projects } });
    const list = within(sheet()).getByRole("list", { name: "Repos" });
    await within(list).findByRole("button", { name: /^docs/ });
    const app = within(list).getByRole("button", { name: /Acme app/ });
    expect(within(list).getByRole("link", { name: "Open Acme app's page" })).toHaveAttribute("href", "/dashboard/projects/prj_app");
    // A project's repos aren't listed again under the others.
    expect(within(list).getByText("Other repos on roll")).toBeInTheDocument();
    expect(within(list).queryAllByRole("button", { name: /^web/ })).toHaveLength(0);
    await userEvent.click(app);
    await userEvent.click(within(list).getByRole("button", { name: /^web/ }));
    await waitFor(() => expect(h.command).toHaveBeenCalledWith("mch_1", expect.any(String), { type: "project.add", path: "", background: true, clone: { owner: "acme", repo: "web" } }));
  });

  it("lists a roll project holding an org's repo and the org's repos under its name, cloning them as the org's", async () => {
    const org = { owner: "roll", name: "roll", full_name: "roll/roll", description: null, visibility: "private" as const, updated_at: 3 };
    const repoGroups = vi.fn(async () => [
      { owner: "acme", org: false, repos },
      { owner: "roll", org: true, repos: [org, { ...org, name: "site", full_name: "roll/site" }] },
      { owner: "shut", org: true, repos: [], closed: "shut keeps its repos to its own machines." },
    ]);
    const projects = vi.fn(async () => [
      { id: "prj_roll", name: "roll", icon: null, repos: ["roll/roll"] },
      // A project of repos the viewer doesn't reach here isn't listed.
      { id: "prj_theirs", name: "Theirs", icon: null, repos: ["someone/else"] },
    ]);
    const { h } = dialog({ services: { repos: vi.fn(async () => repos), repoGroups, projects } });
    const list = within(sheet()).getByRole("list", { name: "Repos" });
    await within(list).findByRole("button", { name: /^site/ });
    expect(within(list).queryByRole("button", { name: /Theirs/ })).not.toBeInTheDocument();
    expect(within(list).getByText("shut keeps its repos to its own machines.")).toBeInTheDocument();
    // Searching an org's name finds its repos.
    await userEvent.type(within(sheet()).getByRole("textbox", { name: "Find a repo" }), "roll/");
    expect(within(list).getByRole("button", { name: /^site/ })).toBeInTheDocument();
    expect(within(list).queryByRole("button", { name: /^web/ })).not.toBeInTheDocument();
    await userEvent.clear(within(sheet()).getByRole("textbox", { name: "Find a repo" }));
    // The project comes first; with one repo, picking it clones that repo.
    await userEvent.click(within(list).getAllByRole("button", { name: /^roll/ })[0]);
    await waitFor(() => expect(h.command).toHaveBeenCalledWith("mch_1", expect.any(String), { type: "project.add", path: "", background: true, clone: { owner: "roll", repo: "roll" } }));
  });

  it("clones one of the owner's repos with its steps shown, retrying with the same command id", async () => {
    let attempts = 0;
    const { h } = dialog({
      reply: (c) => (c.type === "project.add" && ++attempts === 1 ? { type: "error", code: "timeout", message: "no reply in time" } : { type: "created", id: "prj_roll" }),
      services: { repos: vi.fn(async () => repos) },
    });
    const list = within(sheet()).getByRole("list", { name: "Repos" });
    expect(await within(list).findByText("keep the code rolling")).toBeInTheDocument();
    await userEvent.type(within(sheet()).getByRole("textbox", { name: "Find a repo" }), "zzz");
    expect(within(list).getByText("No repo matches", { exact: false })).toBeInTheDocument();
    await userEvent.clear(within(sheet()).getByRole("textbox", { name: "Find a repo" }));
    await userEvent.click(within(list).getByRole("button", { name: /^roll/ }));
    expect(await within(sheet()).findByRole("alert")).toHaveTextContent("no reply in time");
    await userEvent.click(within(within(sheet()).getByRole("list", { name: "Repos" })).getByRole("button", { name: /^roll/ }));
    expect(await within(sheet()).findByRole("status")).toHaveTextContent("acme/roll");
    const clones = h.command.mock.calls.filter(([, , c]) => c.type === "project.add");
    expect(clones.map(([, , c]) => c)).toEqual([
      { type: "project.add", path: "", background: true, clone: { owner: "acme", repo: "roll" } },
      { type: "project.add", path: "", background: true, clone: { owner: "acme", repo: "roll" } },
    ]);
    expect(clones[0][1]).toBe(clones[1][1]);
    // A fresh clone pulls merged changes unless asked not to.
    expect(h.command.mock.calls.some(([, , c]) => c.type === "project.update" && c.settings?.auto_pull === true)).toBe(true);
  });

  it("starts a new roll code repo, its name checked as it's typed", async () => {
    const createProject = vi.fn(async (): Promise<Reply> => ({ type: "created", id: "prj_site" }));
    dialog({ services: { createProject } });
    await userEvent.click(within(sheet()).getByRole("button", { name: "Start a new repo" }));
    const create = await within(sheet()).findByRole("button", { name: "Create and clone" });
    expect(create).toBeDisabled();
    await userEvent.type(within(sheet()).getByRole("textbox", { name: "Repo name" }), "my site");
    expect(within(sheet()).getByText("No spaces: use - or _ instead.")).toBeInTheDocument();
    expect(create).toBeDisabled();
    await userEvent.clear(within(sheet()).getByRole("textbox", { name: "Repo name" }));
    await userEvent.type(within(sheet()).getByRole("textbox", { name: "Repo name" }), "site");
    await userEvent.type(within(sheet()).getByRole("textbox", { name: "Description" }), "The site");
    await userEvent.click(within(sheet()).getByRole("switch", { name: "Private" }));
    await userEvent.click(create);
    await waitFor(() => expect(createProject).toHaveBeenCalledWith("acme", "mch_1", { id: expect.stringMatching(/^cmd_/), background: true, repo: { name: "site", description: "The site", visibility: "public" } }));
  });

  it("imports one of the person's GitHub repos, then clones it; one already imported shows once", async () => {
    const gh = (name: string, over: Partial<GithubRepoChoice> = {}): GithubRepoChoice => ({
      owner: "ada",
      name,
      full_name: `ada/${name}`,
      private: true,
      default_branch: "main",
      pushed_at: null,
      installation_id: 7,
      can_import: true,
      connected_repo: null,
      ...over,
    });
    const imported = vi.fn(async (owner: string, r: GithubRepoChoice) => ({ owner, name: r.name, full_name: `${owner}/${r.name}`, description: null, visibility: "private" as const, updated_at: 3 }));
    const github = {
      me: vi.fn(async () => ({ connected: true as const, enabled: true as const, login: "ada", id: 1, avatar_url: null, expires_at: null })),
      connect: vi.fn(),
      disconnect: vi.fn(),
      repos: vi.fn(async () => ({ installations: [{ id: 7, account: "ada", account_type: "User" as const }], repos: [gh("blog"), gh("roll", { connected_repo: "acme/roll" })], install_url: null, truncated: false })),
      import: imported,
    };
    const { h } = dialog({ reply: () => ({ type: "created", id: "prj_blog" }), services: { repos: vi.fn(async () => repos), github } });
    const list = within(sheet()).getByRole("list", { name: "Repos" });
    await userEvent.click(await within(list).findByRole("button", { name: /blog/ }));
    expect(within(list).getAllByRole("button", { name: /^roll|ada\/roll/ })).toHaveLength(1);
    expect(await within(sheet()).findByRole("status")).toHaveTextContent("acme/blog");
    expect(imported).toHaveBeenCalledWith("acme", expect.objectContaining({ full_name: "ada/blog", installation_id: 7 }), expect.any(Function));
    expect(h.command).toHaveBeenCalledWith("mch_1", expect.any(String), { type: "project.add", path: "", background: true, clone: { owner: "acme", repo: "blog" } });
  });

  it("imports a repository from another of the owner's hosts through the dashboard's own picker, then clones it", async () => {
    resetApi();
    const forgejo: HostConnection = {
      id: "hc_9", kind: "gitea", base_url: "https://git.example.com", scheme: null, username: null, workspace: null, label: null,
      created_by: "acme", created_at: 0, account: "ada", account_note: null, product: "forgejo", repos: [],
    };
    api.hosts.mockResolvedValue({ hosts: [{ kind: "gitea", name: "Gitea", available: true, connect: "token", default_base_url: null, needs_base_url: true, needs_workspace: false, features: { issues: true, changes: true, hooks: true, statuses: true, listing: true } }] });
    api.hostConnections.mockResolvedValue({ connections: [forgejo] });
    api.hostRepos.mockResolvedValue({ repos: [{ path: "ada/site", id: "7", description: null, private: true, archived: false, default_branch: "main", web_url: "https://git.example.com/ada/site", can_push: true, connected_repo: null }], next: null });
    const make = vi.fn(async (owner: string, p: RepoPick) => ({ owner, name: "site", full_name: `${owner}/site`, description: null, visibility: "private" as const, updated_at: 3, pick: p }));
    const { h } = dialog({ reply: () => ({ type: "created", id: "prj_site" }), services: { repos: vi.fn(async () => repos), hosts: { make } } });
    await userEvent.click(within(within(sheet()).getByRole("list", { name: "Repos" })).getByRole("button", { name: /^Another host/ }));
    await userEvent.click(await within(sheet()).findByRole("button", { name: /^Forgejo/ }));
    await userEvent.click(await within(sheet()).findByRole("button", { name: /ada\/site/ }));
    expect(await within(sheet()).findByRole("status")).toHaveTextContent("acme/site");
    expect(make).toHaveBeenCalledWith("acme", expect.objectContaining({ type: "host", owner: "acme", connection: forgejo, repo: expect.objectContaining({ path: "ada/site" }) }), expect.any(Function));
    expect(h.command).toHaveBeenCalledWith("mch_1", expect.any(String), { type: "project.add", path: "", background: true, clone: { owner: "acme", repo: "site" } });
  });

  it("adds to a sandbox that's asleep (it wakes for it), and never to another machine than the one asked for", async () => {
    const nap: Machine = { ...machine(), id: "mch_nap", name: "nap", online: false, sandbox: { local: true, size: "standard", tier: "shared", status: "stopped" } };
    const gone: Machine = { ...machine(), id: "mch_off", name: "old-laptop", online: false };
    const { h } = dialog({ machines: [machine(), nap, gone], on: "mch_nap", services: { repos: vi.fn(async () => repos) } });
    expect(within(sheet()).getByText(/nap is asleep\. Adding a project wakes it/)).toBeInTheDocument();
    const list = within(sheet()).getByRole("list", { name: "Repos" });
    await userEvent.click(await within(list).findByRole("button", { name: /^roll/ }));
    await waitFor(() => expect(h.command).toHaveBeenCalledWith("mch_nap", expect.any(String), expect.objectContaining({ type: "project.add" })));
    act(() => closeProjectDialog());
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    // Offline: it says so, and adding goes to another machine only when asked.
    act(() => openProjectDialog({ kind: "add", machine: "mch_off" }));
    expect(await screen.findByText(/old-laptop is offline/)).toBeInTheDocument();
    expect(screen.queryByRole("list", { name: "Repos" })).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: "Add it to another machine" }));
    expect(await screen.findByRole("list", { name: "Repos" })).toBeInTheDocument();
  });

  it("repo names: what the server takes", () => {
    expect(repoNameProblem("")).toBeNull();
    expect(repoNameProblem("site")).toBeNull();
    expect(repoNameProblem("my.site_v2-x")).toBeNull();
    expect(repoNameProblem(".hidden")).toMatch(/not starting with a dot/);
    expect(repoNameProblem("a/b")).toMatch(/only/);
    expect(repoNameProblem("site.git")).toBe("Leave off .git.");
    expect(repoNameProblem("x".repeat(101))).toBe("At most 100 characters.");
  });
});
