import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { appsApi, type Quote, type Service } from "@/lib/apps-api";
import { forgetKnown } from "@/lib/known";
import type { Environment } from "@/lib/secrets-api";
import type { ProjectCan, WorkspaceProject } from "@/lib/workspace-api";
import { dataFor, environmentsOf, wrongName, type Rule } from "./environments";
import type { May } from "./may";
import { NewEnvironment } from "./new-environment";
import { openTeam } from "./team/open";

const asked = vi.hoisted(() => [] as string[]);
/** What Secrets says is in the new one, and how previews copy. */
const there = vi.hoisted(() => ({ secrets: 0, rule: {} as object }));
vi.mock("@/lib/apps-api", async (orig) => {
  const real = await orig<typeof import("@/lib/apps-api")>();
  return { ...real, appsApi: { ...real.appsApi, putEnvironment: vi.fn(), removeEnvironment: vi.fn(), deploy: vi.fn(), environment: vi.fn(), activity: vi.fn(), quote: vi.fn() } };
});
vi.mock("@/lib/previews-api", async (orig) => {
  const real = await orig<typeof import("@/lib/previews-api")>();
  return { ...real, previewsApi: { ...real.previewsApi, settings: async () => there.rule } };
});
vi.mock("@/lib/workspace-api", async (orig) => {
  const real = await orig<typeof import("@/lib/workspace-api")>();
  return { ...real, workspaceApi: { ...real.workspaceApi, members: async () => [{ user: "usr_1", handle: "iris", role: "admin" }] } };
});
vi.mock("./team/role", async (orig) => ({ ...(await orig<typeof import("./team/role")>()), useAsks: () => ({ now: [] }) }));
vi.mock("./team/people", async (orig) => ({ ...(await orig<typeof import("./team/people")>()), useProjectPeople: () => ({ people: [["iris", "admin"], ["lee", "developer"]].map(([handle, role]) => ({ handle, ways: [{ role }] })), unseen: [] }) }));
vi.mock("./team/open", async (orig) => ({ ...(await orig<typeof import("./team/open")>()), openTeam: vi.fn() }));
vi.mock("@/lib/secrets-api", async (orig) => ({
  ...(await orig<typeof import("@/lib/secrets-api")>()),
  secretsApi: () => ({ createEnvironment: async (e: { slug: string }) => void asked.push(`secrets ${e.slug}`), deleteEnvironment: async (env: string) => void asked.push(`secrets gone ${env}`), environmentDeletion: async () => ({ secrets: there.secrets, breaks: [], confirm: false, needs_request: false }) }),
}));
vi.mock("@/lib/workspace-store", async (orig) => ({ ...(await orig<typeof import("@/lib/workspace-store")>()), refreshInventory: vi.fn(async () => {}) }));

const app = (name: string, envs: string[], { source = "repo", links = [], run = {} }: { source?: string; links?: [string, string][]; run?: Partial<Service["run"]> } = {}) =>
  ({ id: name, name, run: { type: "web", min_instances: 0, max_instances: 2, ...run }, source: { kind: source, repo: "acme/shop" }, links: links.map(([kind, ref]) => ({ kind, ref })), environments: envs.map((e) => ({ name: e, ephemeral: e.startsWith("pr-"), latest: { id: "dep" } })) }) as unknown as Service;
const kept = (slug: string, secrets: number) => ({ slug, name: slug, secrets }) as Environment;
const services = [app("web", ["production"]), app("api", ["production", "staging", "pr-7"], { links: [["postgres", "db"], ["service", "web"]] }), app("worker", ["production"], { source: "upload" })];
const all = { on: () => true, deploys: () => true, again: () => {} } as unknown as May;

/** What was done in an app's environments, newest first. Its making is there too. */
const log = (...kinds: string[]) => [...kinds, "audit.environment"].map((kind) => ({ kind, environment: "qa" })) as Awaited<ReturnType<typeof appsApi.activity>>;
const variables = vi.fn();
const show = async (may = all, secrets = [kept("production", 22)], apps = services, from?: string) => {
  render(<NewEnvironment app={from} project={{ id: "prj", name: "shop" } as WorkspaceProject} services={apps} secrets={secrets} may={may} nameOf={(key) => key.split(":")[1]} open onClose={() => {}} onChanged={() => {}} look={{ app: vi.fn(), variables, secrets: vi.fn() }} />);
  await screen.findByLabelText("Name");
};
const name = (value: string) => fireEvent.change(screen.getByLabelText("Name"), { target: { value } });
const press = (label: string) => fireEvent.click(screen.getByRole("button", { name: label }));

beforeEach(() => {
  forgetKnown();
  asked.length = 0;
  Object.assign(there, { secrets: 0, rule: { data: "branch", resources: {}, masking: {} } });
  vi.mocked(openTeam).mockReset();
  vi.mocked(appsApi.environment).mockReset().mockResolvedValue({ latest: null, active: null } as never);
  vi.mocked(appsApi.activity).mockReset().mockResolvedValue(log());
  vi.mocked(appsApi.putEnvironment).mockReset().mockImplementation(async (id, env, body) => void asked.push(`${id} ${env} ${JSON.stringify(body)}`) as never);
  vi.mocked(appsApi.removeEnvironment).mockReset().mockImplementation(async (id, env) => void asked.push(`${id} gone ${env}`) as never);
  // $5 a month for each instance.
  vi.mocked(appsApi.quote).mockReset().mockImplementation(async (run) => ({ month: { least: run.min_instances! * 5, most: run.max_instances! * 5 }, scheduled_idle_hour: null }) as Quote);
  vi.mocked(appsApi.deploy).mockReset().mockImplementation(async (id, env) => void asked.push(`${id} deploy ${env}`) as never);
});

describe("a new environment for a whole project", () => {
  it("makes it in Secrets first and then in every app, and deploys only what can be deployed from here", async () => {
    await show();
    name("qa");
    fireEvent.change(screen.getByLabelText("Branch"), { target: { value: "qa-branch" } });
    press("Make it");
    await screen.findByText("qa is there");
    const from = '{"branch":"qa-branch","variables_from":"production"}';
    expect(asked).toEqual(["secrets qa", `web qa ${from}`, `api qa ${from}`, 'worker qa {"variables_from":"production"}']);
    asked.length = 0;
    press("Deploy 2 apps");
    await waitFor(() => expect(asked).toEqual(["web deploy qa", "api deploy qa"]));
    expect(await screen.findByText("roll up -s worker -e qa")).toBeTruthy();
    // What's deployed isn't taken back with one press.
    expect(screen.queryByRole("button", { name: "Undo" })).toBeNull();
  });

  it("is for one app alone when it's asked from that app's page, and says which of those it uses won't be there", async () => {
    await show(all, undefined, undefined, "api");
    name("qa");
    const ticks = () => screen.getAllByRole("checkbox").map((c) => (c as HTMLInputElement).checked);
    expect(ticks()).toEqual([false, true, false, false]);
    expect(screen.getByText("api uses it, and won't find it there")).toBeTruthy();
    expect(screen.getByText("Has no qa, so the apps get none of its values")).toBeTruthy();
    fireEvent.click(screen.getByRole("checkbox", { name: "web" }));
    expect(screen.queryByText("api uses it, and won't find it there")).toBeNull();
    press("Make it");
    await screen.findByText("qa is there");
    expect(asked).toEqual(['web qa {"variables_from":"production"}', 'api qa {"variables_from":"production"}']);
  });

  it("says before it's made when its apps begin to run, and what they can cost then", async () => {
    await show(all, [], [app("web", ["production"]), app("worker", ["production"], { run: { type: "worker", min_instances: 1, max_instances: 1 } })]);
    expect(await screen.findByText("Nothing runs until it's deployed. Then its apps cost at most $15.00 a month. worker runs all the time.")).toBeTruthy();
    fireEvent.click(screen.getByRole("checkbox", { name: "worker" }));
    fireEvent.change(screen.getByLabelText("Branch"), { target: { value: "qa" } });
    expect(await screen.findByText("Nothing runs until it's deployed, by hand or by a push to qa. Then web costs at most $10.00 a month, and nothing while nobody uses it.")).toBeTruthy();
  });

  it("says which app didn't get it and why, and sends only that one again", async () => {
    vi.mocked(appsApi.putEnvironment).mockRejectedValueOnce(new Error("no free hostname for this environment"));
    await show();
    name("qa");
    press("Make it");
    expect(await screen.findByText("No free hostname for this environment.")).toBeTruthy();
    expect(screen.getByText("web doesn't have it yet.")).toBeTruthy();
    asked.length = 0;
    fireEvent.click(await screen.findByRole("button", { name: "Try again" }));
    await waitFor(() => expect(asked).toEqual(['web qa {"variables_from":"production"}']));
  });

  it("names the variables an app didn't get and why, and opens where they're set", async () => {
    vi.mocked(appsApi.putEnvironment).mockResolvedValueOnce({ not_copied: [{ name: "PASS", why: "sealed in production" }, { name: "KEY", why: "sealed in production" }, { name: "URL", why: "a reference to db's variables needs reveal on db in qa" }] } as never);
    await show();
    name("qa");
    press("Make it");
    expect(await screen.findByText("PASS and KEY weren't copied: sealed in production.")).toBeTruthy();
    expect(screen.getByText("URL wasn't copied: a reference to db's variables needs reveal on db in qa.")).toBeTruthy();
    press("Set them");
    expect(variables).toHaveBeenCalledWith("web", "qa");
  });

  it("takes back what it made, and what stays says why and can be tried again", async () => {
    await show();
    name("qa");
    press("Make it");
    await screen.findByText("qa is there");
    asked.length = 0;
    vi.mocked(appsApi.removeEnvironment).mockRejectedValueOnce(new Error("a deploy is on its way"));
    press("Undo");
    expect(await screen.findByText("A deploy is on its way.")).toBeTruthy();
    expect(asked.sort()).toEqual(["api gone qa", "secrets gone qa", "worker gone qa"]);
    asked.length = 0;
    await waitFor(() => expect((screen.getByRole("button", { name: "Undo" }) as HTMLButtonElement).disabled).toBe(false));
    press("Undo");
    await screen.findByText("New environment");
    expect(asked).toEqual(["web gone qa"]);
    expect((screen.getByLabelText("Name") as HTMLInputElement).value).toBe("qa");
  });

  it.each([
    ["changed an app's variables there", () => vi.mocked(appsApi.activity).mockResolvedValueOnce(log("audit.variables")), "It was changed since."],
    ["deployed one there", () => vi.mocked(appsApi.environment).mockResolvedValueOnce({ latest: { id: "dep" }, active: null } as never), "It was deployed since."],
    ["put values in Secrets", () => void (there.secrets = 2), "There are 2 values in it by now."],
    ["did what can't be read", () => vi.mocked(appsApi.activity).mockRejectedValueOnce(new Error("offline")), "roll can't tell whether it was changed since, so nothing was taken back."],
  ])("takes nothing back once somebody %s", async (_, meanwhile, why) => {
    await show();
    name("qa");
    press("Make it");
    await screen.findByText("qa is there");
    asked.length = 0;
    meanwhile();
    press("Undo");
    expect(await screen.findByText(why)).toBeTruthy();
    expect(screen.getByText(/so nothing was taken back\.$/)).toBeTruthy();
    expect(asked).toEqual([]);
    expect(screen.getByText("qa is there")).toBeTruthy();
  });

  it("leaves out an app where only an admin may, and leads to asking for that", async () => {
    // As rolld answers a developer: an app's staging is theirs, a new environment of one with data isn't.
    const said = { project: { can: [], ask: [] }, resources: { "service:api": { can: ["read"], ask: ["write"] } } } as unknown as ProjectCan;
    await show({ ...all, said, on: (key: string, _: string, env?: string) => key === "service:worker" || env === "staging" } as May);
    name("qa");
    expect(screen.getByText("An admin has to: it uses db")).toBeTruthy();
    expect(await screen.findByText(/^Ask iris\./)).toBeTruthy();
    press("Ask for a role");
    expect(openTeam).toHaveBeenCalledWith({ what: "role", link: expect.stringMatching(/^\?elevate=admin&for=1h&env=qa&/) });
    press("Make it");
    await screen.findByText("qa is there");
    expect(asked.map((a) => a.split(" ")[0])).toEqual(["worker"]);
  });

  it("says first what would reach Production, and makes it without that when asked", async () => {
    const jobs = [app("mailer", ["production"], { links: [["tasks", "jobs"]] })];
    await show(all, [], jobs);
    name("qa");
    expect(screen.getByText(/mailer would use Production's own jobs/)).toBeTruthy();
    press("Leave jobs out");
    expect(screen.queryByText(/mailer would use Production's own jobs/)).toBeNull();
    press("Make it");
    await waitFor(() => expect(asked).toEqual(['mailer qa {"variables_from":"production","data":"branch"}']));
  });

  it("starts a protected one empty and says so, and copies everything in it only after a yes that names who can see it then", async () => {
    const cache: [string, string] = ["redis", "cache"];
    const apps = [app("web", ["production"], { links: [cache] }), app("worker", ["production", "staging"], { links: [cache, ["redis", "sessions"]], run: { type: "worker" } })];
    const empty = [{ resource: "redis:cache", name: "cache", may_copy: true }, { resource: "redis:sessions", name: "sessions", may_copy: false }];
    // What a rule copies into previews still starts empty in an environment of its own.
    there.rule = { data: "branch", resources: { "redis:cache": "branch" }, masking: {}, empty: empty.slice(1), empty_environments: empty };
    const yes = vi.spyOn(window, "confirm").mockReturnValue(false);
    await show(all, [], apps);
    name("qa");
    expect(await screen.findByText(/^cache starts empty in qa, because it's protected\./)).toBeTruthy();
    expect(screen.getByText(/^sessions starts empty in qa, because it's protected\. Only somebody who may open sessions itself can have it copied\.$/)).toBeTruthy();
    press("Copy everything in it");
    expect(yes.mock.lastCall![0]).toContain("Copy everything in cache to qa? Who can open the copy: iris.");
    expect(yes.mock.lastCall![0]).toContain("Whoever visits web in qa sees what it shows from it.");
    yes.mockReturnValue(true);
    press("Copy everything in it");
    expect(await screen.findByText(/^Everything in cache is copied to qa, unmasked\./)).toBeTruthy();
    // The yes was for qa. staging has its own already, from the app that's there.
    name("staging");
    expect(screen.queryByText(/^(Everything in )?cache/)).toBeNull();
    name("demo");
    expect(screen.getByText(/^cache starts empty in demo/)).toBeTruthy();
    press("Copy everything in it");
    await screen.findByText(/^Everything in cache is copied to demo/);
    press("Make it");
    await screen.findByText("demo is there");
    const from = '{"variables_from":"production","copies":["redis:cache"]}';
    expect(asked).toEqual([`web demo ${from}`, `worker demo ${from}`]);
    expect(screen.getByText(/^sessions starts empty in demo/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Start it empty" })).toBeNull();
  });

  it("says what the copy holds once it's made, as the server said", async () => {
    there.rule = { data: "branch", resources: {}, masking: {}, empty_environments: [{ resource: "redis:cache", name: "cache", may_copy: true }] };
    vi.mocked(appsApi.putEnvironment).mockResolvedValueOnce({ data: { mode: "branch", branches: [{ kind: "redis", ref: "cache", masked: false }], left_out: [], failed: [] } } as never);
    await show(all, [], [app("api", ["production"], { links: [["redis", "cache"]] })]);
    name("qa");
    await screen.findByText(/^cache starts empty in qa/);
    press("Make it");
    expect(await screen.findByText("Everything in cache is copied to qa, unmasked.")).toBeTruthy();
    expect(screen.queryByText(/starts empty/)).toBeNull();
  });

  it("says nothing about it where the server doesn't", async () => {
    there.rule = { data: "branch", resources: {}, masking: {}, empty: [{ resource: "redis:cache", name: "cache", may_copy: true }] };
    await show(all, [], [app("api", ["production"], { links: [["redis", "cache"]] })]);
    name("qa");
    expect(await screen.findByText("Production's data goes into qa's copy of cache unmasked.")).toBeTruthy();
    expect(screen.queryByText(/protected/)).toBeNull();
  });

  it("says when Production's data goes into it unmasked", async () => {
    await show(all, [], [app("api", ["production"], { links: [["postgres", "db"], ["redis", "cache"]] })]);
    name("qa");
    expect(await screen.findByText("Production's data goes into qa's copy of cache unmasked.")).toBeTruthy();
    expect(screen.getByText(/^qa gets its own copy of db, with all the data\. Names, emails .* are masked in it\.$/)).toBeTruthy();
  });
});

describe("the environments of a project", () => {
  it("are each there once, with their apps and what Secrets keeps by that name, and no previews", () => {
    // The gateway's own server isn't one of them, whatever it's called; somebody's app is.
    const list = environmentsOf([...services, app("mcp-linear", ["production", "mcp"]), app("mcp-server", ["staging"])], [kept("demo", 3), kept("development", 14), kept("staging", 18)]);
    expect(list.map((p) => [p.name, p.apps.map((a) => a.name).join(), p.kept?.secrets])).toEqual([["production", "web,api,worker", undefined], ["staging", "api,mcp-server", 18], ["development", "", 14], ["demo", "", 3]]);
  });
  it("don't take a name roll keeps for something else", () => {
    expect(["qa", "qa_1", "mcp", "pv-1"].map((n) => !!wrongName(n))).toEqual([false, true, true, true]);
  });
  it("copy an app's data by the project's rule, except what can't be copied", () => {
    const say = (links: [string, string][], rule?: Partial<Rule> | null) => {
      const { copied, left, shared } = dataFor([app("api", [], { links })], (key) => key.split(":")[1], rule && { data: "branch", resources: {}, masking: {}, ...rule });
      return [copied.map((c) => `${c.what} ${c.how}${c.kept ? ` but ${c.kept}` : ""}`), left.map((l) => l.what), shared.flatMap((s) => s.what)];
    };
    const links: [string, string][] = [["redis", "cache"], ["postgres", "db"], ["queue", "mails"], ["tasks", "jobs"]];
    expect(say(links)).toEqual([["db undefined", "cache undefined", "mails undefined"], ["jobs"], []]);
    expect(say(links, { masking: { "postgres:db": { "public.users.city": "keep", "public.users.email": "email" } } })).toEqual([["db masked but 1", "cache unmasked", "mails empty"], ["jobs"], []]);
    // Without previews on this roll nothing masks a copy.
    expect(say(links, null)[0]).toEqual(["db unmasked", "cache unmasked", "mails empty"]);
    // Only the structure: what hasn't that way isn't copied at all.
    expect(say(links, { data: "schema" })).toEqual([["db empty", "mails empty"], ["cache", "jobs"], []]);
    expect(say(links, { resources: { "postgres:db": "subset", "redis:cache": "skip" } })).toEqual([["db part", "mails empty"], ["cache", "jobs"], []]);
    expect(say([["tasks", "jobs"]], {})).toEqual([[], [], ["jobs"]]);
  });
});
