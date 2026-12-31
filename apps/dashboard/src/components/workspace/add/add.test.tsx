import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { appsApi, type Plan, type ProjectImport, type Service } from "@/lib/apps-api";
import { ApiError } from "@/lib/roll-api";
import { codeApi, type Repo } from "@/lib/code-api";
import { forgetKnown } from "@/lib/known";
import * as projectRepos from "@/lib/project-repos";
import { storageApi } from "@/lib/storage-api";
import { workspace, type Staged, type WorkspaceState } from "@/lib/workspace-store";
import { workspaceApi, type WorkspaceProject } from "@/lib/workspace-api";
import { canOf } from "../../resource/page";
import type { May } from "../may";
import { Add, type Adding, type Lands } from ".";
import { AddComing, type Early } from "./coming";

const vars = vi.hoisted(() => ({ write: vi.fn(async (_: unknown) => true) }));
const git = vi.hoisted(() => ({ hub: { at: "off" } as object, reload: vi.fn(), connect: vi.fn(), owners: undefined as object[] | undefined }));
vi.mock("../github-import", async (orig) => ({ ...(await orig<typeof import("../github-import")>()), useGithub: () => ({ hub: git.hub, reload: git.reload }), useGithubTrip: () => ({ connect: git.connect }) }));
vi.mock("../repo-picker", async (orig) => ({ ...(await orig<typeof import("../repo-picker")>()), useRepoOwner: () => ({ owner: "acme", owners: git.owners, first: false }) }));
vi.mock("../../resource/secrets/write", async (orig) => ({ ...(await orig<typeof import("../../resource/secrets/write")>()), useWrite: () => vars }));
// jsdom's files have no streams to pack.
vi.mock("@/lib/bundle", async (orig) => ({ ...(await orig<typeof import("@/lib/bundle")>()), gzip: async (b: Blob) => b }));
vi.mock("@/lib/secrets-api", async (orig) => ({
  ...(await orig<typeof import("@/lib/secrets-api")>()),
  // LOG_LEVEL is in Staging already.
  secretsApi: () => ({ grid: async () => ({ rows: [{ key: "LOG_LEVEL", cells: { staging: {} } }] }) }),
}));

const placed = (kind: string, ref: string, i: number) => ({ kind, ref, x: 48 + i * 400, y: 48, added_at: i });
const view = (kind: string, ref: string, name: string) => ({ kind, ref, name, sub: "", state: "online", stateLabel: "Running", meta: "", stats: [], facts: [] });
const everything: May = { arranges: true, moves: true, adds: true, makes: () => true, on: () => true, deploys: () => true, card: (kind) => canOf(kind, "admin"), lends: () => true, joins: () => true, again: () => {} };
const lands = () => ({ make: vi.fn(), app: vi.fn(), repo: vi.fn(), server: vi.fn(), place: vi.fn(), join: vi.fn(), secret: vi.fn(), note: vi.fn(), sheet: vi.fn() }) satisfies Lands;
/** `app`: an app called web is here too. */
function open({ stores = [] as string[], app = false, kinds = ["service", "postgres", "redis", "repo"], may = everything, adding = {} as Partial<Adding>, early = undefined as { current: Early } | undefined, staged = [] as Staged[], /** Open only to roll's own admins. */ refused = [] as string[], /** In no project. */ loose = [] as ReturnType<typeof view>[], /** On the canvas too. */ cards = [] as object[], /** As the server lists them. */ services = [] as Service[] } = {}) {
  const project = { id: "prj_1", name: "shop", role: "admin", resources: [...stores.map((s, i) => placed("postgres", "proj_" + s, i)), ...(app ? [placed("service", "svc_web", stores.length)] : []), ...cards] } as unknown as WorkspaceProject;
  const ws = { status: "ready", projects: [project], inventory: new Map([...stores.map((s) => ["postgres:proj_" + s, view("postgres", "proj_" + s, s)] as const), ...(app ? [["service:svc_web", view("service", "svc_web", "web")] as const] : []), ...loose.map((v) => [`${v.kind}:${v.ref}`, v] as const)]), kinds: new Set(kinds), off: new Set(["service", "postgres", "redis", "repo"].filter((k) => !kinds.includes(k))), refused: new Set(refused), spend: new Map(), staged: { prj_1: staged } } as unknown as WorkspaceState;
  const to = lands(), close = vi.fn();
  const envs = [{ slug: "staging", name: "Staging" }, { slug: "production", name: "Production", protected: true }] as unknown as Parameters<typeof Add>[0]["envs"];
  render(<Add adding={{ place: "middle", ...adding }} ws={ws} project={project} may={may} services={services} envs={envs} spot={() => ({ x: 10, y: 20 })} lands={to} early={early} close={close} />);
  return { to, close, box: screen.getByRole("textbox", { name: "Add" }) as HTMLInputElement };
}
const type = (box: HTMLElement, value: string) => fireEvent.change(box, { target: { value } });
const enter = async (box: HTMLElement) => act(async () => void fireEvent.keyDown(box, { key: "Enter" }));

beforeEach(() => {
  vi.spyOn(codeApi, "repos").mockResolvedValue([{ id: "r1", owner: "acme", name: "reports", full_name: "acme/reports", default_branch: "main", web_url: "https://roll.sh/acme/reports", updated_at: 5, languages: { Python: 1 } } as unknown as Repo]);
  vi.spyOn(appsApi, "plan").mockResolvedValue({ provider: "python", framework: "fastapi", port: 8000, uses: ["postgres"], variables: [], notes: [] } as unknown as Plan);
  vi.spyOn(appsApi, "create").mockResolvedValue({ id: "svc_1", name: "reports", environments: [] } as unknown as Service);
  vi.spyOn(workspace, "make").mockResolvedValue("proj_new");
});
afterEach(() => {
  vi.restoreAllMocks();
  forgetKnown();
  vars.write.mockClear();
  Object.assign(git, { hub: { at: "off" }, owners: undefined });
});

describe("adding to a project", () => {
  it("makes a database in one press, with a good name, where the next card goes", async () => {
    vi.spyOn(window, "matchMedia").mockReturnValue({ matches: true, addEventListener() {}, removeEventListener() {} } as unknown as MediaQueryList); // A mouse: the box has the focus.
    const { to, box } = open();
    await waitFor(() => expect(document.activeElement).toBe(box));
    fireEvent.click(screen.getByRole("button", { name: "Postgres" }));
    await waitFor(() => expect(to.make).toHaveBeenCalledWith("postgres", "shop-db", { x: 10, y: 20 }, undefined, undefined));
  });

  it("has an app among the kinds, which asks where its code is", async () => {
    const { box } = open();
    fireEvent.click(screen.getByRole("button", { name: "App" }));
    expect(box.placeholder).toBe("Find a repository, or paste a link or an image");
    for (const way of [/acme\/reports/, /^A folder/, /^Compose or \.env file/, /^A new app from a starter/, /^Something ready to run/]) expect(await screen.findByRole("button", { name: way })).toBeTruthy();
    cleanup();
    open({ kinds: ["redis", "repo"] });
    expect(screen.queryByRole("button", { name: "App" })).toBeNull();
  });

  it("names what's only open to roll's admins, to whoever can't make it", () => {
    const { box } = open({ refused: ["bucket", "tasks", "mysql"] });
    expect(screen.getByText("Bucket and Tasks aren't available here yet.")).toBeTruthy();
    type(box, "bucket");
    expect(screen.getByText("Bucket isn't available here yet.")).toBeTruthy();
  });

  it("keeps what's typed or pasted before its code is here", async () => {
    vi.spyOn(window, "matchMedia").mockReturnValue({ matches: true, addEventListener() {}, removeEventListener() {} } as unknown as MediaQueryList);
    const before = (act: (box: HTMLElement) => void) => {
      const early = { current: { text: "" } as Early };
      const { unmount } = render(<AddComing adding={{ place: "middle" }} links early={early} close={() => {}} />);
      const box = screen.getByRole("textbox", { name: "Add" });
      expect(document.activeElement).toBe(box);
      act(box);
      expect(document.body.innerHTML).not.toContain("not_a_real");
      unmount();
      return open({ early });
    };
    const typed = before((box) => type(box, "redis sessions"));
    expect(typed.box.value).toBe("redis sessions");
    expect(document.activeElement).toBe(typed.box);
    cleanup();
    before((box) => fireEvent.paste(box, { clipboardData: { getData: () => "MAILGUN_KEY=not_a_real_one\nB=not_a_real_other" } }));
    expect(await screen.findByText("MAILGUN_KEY")).toBeTruthy();
    expect(document.body.innerHTML).not.toContain("not_a_real");
  });

  it("calls it what was typed", async () => {
    const { to, box } = open();
    type(box, "redis sessions");
    await enter(box);
    expect(to.make).toHaveBeenCalledWith("redis", "sessions", { x: 10, y: 20 }, undefined, undefined);
  });

  it("makes the Postgres version that was picked, or typed", async () => {
    // The server says which there are.
    vi.spyOn(globalThis, "fetch").mockImplementation(async (url) => (String(url).endsWith("/v1/health") ? new Response(JSON.stringify({ pg_versions: [16, 17, 18], default_pg_version: 18 })) : new Response("{}", { status: 404 })));
    const { to, box } = open();
    fireEvent.click(await screen.findByRole("button", { name: /^Postgres 18/ }));
    fireEvent.click(screen.getByRole("radio", { name: "17" }));
    type(box, "postgres orders");
    await enter(box);
    expect(to.make).toHaveBeenLastCalledWith("postgres", "orders", { x: 10, y: 20 }, undefined, { pg_version: 17 });
    cleanup();
    const again = open();
    await screen.findByRole("button", { name: /^Postgres 18/ });
    type(again.box, "postgres 16 old");
    await enter(again.box);
    expect(again.to.make).toHaveBeenLastCalledWith("postgres", "old", { x: 10, y: 20 }, undefined, { pg_version: 16 });
  });

  it("makes a search cluster with a daily backup unless it's switched off, and says what that costs", async () => {
    const info = vi.spyOn(globalThis, "fetch").mockImplementation(async (url) => (String(url).endsWith("/v1/search") ? new Response(JSON.stringify({ backup_days: 14 })) : new Response("{}", { status: 404 })));
    const kinds = ["service", "search"];
    const { to, box } = open({ kinds });
    type(box, "search");
    const backup = await screen.findByRole("switch", { name: "Daily backup" });
    expect(backup).toBeChecked();
    expect(screen.getByText(/One copy a day, kept for 14 days\. .*charged as storage/)).toBeTruthy();
    fireEvent.click(backup);
    fireEvent.click(backup);
    expect(backup).toBeChecked();
    fireEvent.click(backup);
    expect(backup).not.toBeChecked();
    type(box, "search products");
    await enter(box);
    expect(to.make).toHaveBeenLastCalledWith("search", "products", { x: 10, y: 20 }, undefined, { backups: false });
    cleanup();
    forgetKnown();
    info.mockClear();
    // A server that makes none has nothing to switch off.
    info.mockImplementation(async (url) => (String(url).endsWith("/v1/search") ? new Response(JSON.stringify({ backup_days: 0 })) : new Response("{}", { status: 404 })));
    const none = open({ kinds });
    type(none.box, "search");
    await waitFor(() => expect(info).toHaveBeenCalled());
    expect(screen.queryByRole("switch")).toBeNull();
    await enter(none.box);
    expect(none.to.make).toHaveBeenLastCalledWith("search", expect.any(String), { x: 10, y: 20 }, undefined, undefined);
  });

  it("says how a repository runs before it's deployed, and joins it to the database that's here", async () => {
    const { to, box } = open({ stores: ["main"] });
    type(box, "acme/reports");
    expect(await screen.findByText(/FastAPI · port 8000/)).toBeTruthy();
    expect(screen.getByRole("button", { name: /Connects to main/ })).toBeTruthy();
    expect(appsApi.create).not.toHaveBeenCalled();
    await enter(box);
    await waitFor(() => expect(to.app).toHaveBeenCalled());
    expect(vi.mocked(appsApi.create).mock.calls[0][0]).toMatchObject({ project: "prj_1", name: "reports", source: { kind: "repo", repo: "acme/reports" }, links: [{ kind: "postgres", ref: "proj_main" }] });
  });

  it("takes Enter for their code after New project, never for one more of what that made", async () => {
    const asked = { stores: ["shop-db"], adding: { code: true } };
    vi.mocked(codeApi.repos).mockResolvedValue([]);
    const none = open(asked);
    await waitFor(() => expect(codeApi.repos).toHaveBeenCalled());
    await enter(none.box);
    expect(none.to.make).not.toHaveBeenCalled();
    cleanup();
    forgetKnown();
    vi.mocked(codeApi.repos).mockResolvedValue([{ id: "r1", owner: "acme", name: "reports", full_name: "acme/reports", default_branch: "main", web_url: "https://roll.sh/acme/reports", updated_at: 5 } as unknown as Repo]);
    const { to, box } = open(asked);
    await screen.findByText(/FastAPI · port 8000/);
    await enter(box);
    await waitFor(() => expect(to.app).toHaveBeenCalled());
    expect(to.make).not.toHaveBeenCalled();
    expect(vi.mocked(appsApi.create).mock.calls[0][0]).toMatchObject({ source: { repo: "acme/reports" }, links: [{ kind: "postgres", ref: "proj_shop-db" }] });
  });

  it("makes up a secret the app asks for, and shows it to nobody", async () => {
    vi.mocked(appsApi.plan).mockResolvedValue({ provider: "node", framework: "hono", port: 8787, uses: [], variables: ["SESSION_SECRET"], notes: [] } as unknown as Plan);
    const { to, box } = open();
    type(box, "acme/reports");
    fireEvent.click(await screen.findByRole("button", { name: "Make one up" }));
    await enter(box);
    await waitFor(() => expect(to.app).toHaveBeenCalled());
    const sent = vi.mocked(appsApi.create).mock.calls[0][0];
    expect(sent.variables?.SESSION_SECRET).toMatch(/^[A-Za-z0-9]{64}$/);
    expect(sent.sealed).toEqual(["SESSION_SECRET"]);
    expect(document.body.innerHTML).not.toContain(sent.variables!.SESSION_SECRET);
  });

  it("joins a new function to the card it was made from", async () => {
    vi.spyOn(appsApi, "uploadDeploy").mockResolvedValue({ id: "dep_1" } as never);
    const { to } = open({ stores: ["main"], adding: { from: "postgres:proj_main" } });
    fireEvent.click(await screen.findByRole("button", { name: "Function" }));
    await waitFor(() => expect(to.app).toHaveBeenCalled());
    expect(vi.mocked(appsApi.create).mock.calls[0][0].links).toEqual([{ kind: "postgres", ref: "proj_main" }]);
  });

  it("joins an app to the database that's here, and makes a second one only for whoever picks that", async () => {
    const from = { stores: ["main"], app: true, adding: { from: "service:svc_web" } };
    const { to, box } = open(from);
    await enter(box);
    expect(to.join).toHaveBeenCalledWith("service:svc_web", "postgres:proj_main", undefined);
    cleanup();
    const again = open(from);
    type(again.box, "database");
    await enter(again.box);
    expect(again.to.join).toHaveBeenCalledWith("service:svc_web", "postgres:proj_main", undefined);
    expect(again.to.make).not.toHaveBeenCalled();
    cleanup();
    const other = open(from);
    fireEvent.click(screen.getByRole("button", { name: "Postgres" }));
    expect(other.to.make).toHaveBeenCalledWith("postgres", "shop-db", { x: 10, y: 20 }, { service: "svc_web", kind: "postgres" }, undefined);
  });

  it("asks what an app may do with a bucket's files as they're joined: to read them, unless more is picked by who may give it", async () => {
    const services = [{ id: "svc_web", name: "web", environments: [], source: { kind: "image" }, links: [], link_access: ["bucket"] }] as unknown as Service[];
    const from = { app: true, services, kinds: ["service", "bucket"], loose: [view("bucket", "assets", "assets")], cards: [placed("bucket", "assets", 1)], adding: { from: "service:svc_web" } };
    const { to, box } = open(from);
    expect(await screen.findByRole("radio", { name: "Read files" })).toBeChecked();
    await enter(box);
    expect(to.join).toHaveBeenCalledWith("service:svc_web", "bucket:assets", "read");
    cleanup();
    const more = open(from);
    fireEvent.click(await screen.findByRole("radio", { name: "Read, add and delete files" }));
    await enter(more.box);
    expect(more.to.join).toHaveBeenCalledWith("service:svc_web", "bucket:assets", "write");
    cleanup();
    // Nobody is offered what they'd be refused.
    const { to: theirs, box: plus } = open({ ...from, may: { ...everything, on: (_, action) => action !== "admin" } });
    expect(await screen.findByRole("radio", { name: "Read, add and delete files" })).toBeDisabled();
    await enter(plus);
    expect(theirs.join).toHaveBeenCalledWith("service:svc_web", "bucket:assets", "read");
    cleanup();
    // A press on one shows the choice first, and a new one for the app is asked about too. A server from before has nothing to choose.
    const pressed = open({ ...from, loose: [view("bucket", "assets", "assets"), view("bucket", "logs", "logs")], cards: [placed("bucket", "assets", 1), placed("bucket", "logs", 2)] });
    fireEvent.click(await screen.findByRole("button", { name: /^logs/ }));
    expect(pressed.to.join).not.toHaveBeenCalled();
    fireEvent.click(await screen.findByRole("radio", { name: "Read, add and delete files" }));
    fireEvent.click(screen.getByRole("button", { name: /^logs/ }));
    expect(pressed.to.join).toHaveBeenCalledWith("service:svc_web", "bucket:logs", "write");
    cleanup();
    const made = open(from);
    fireEvent.click(await screen.findByRole("button", { name: "Bucket" }));
    expect(made.to.make).not.toHaveBeenCalled();
    // It's empty, so what an app made it for is to fill it.
    expect(await screen.findByRole("radio", { name: "Read, add and delete files" })).toBeChecked();
    type(made.box, "bucket uploads");
    await screen.findByRole("radio", { name: "Read, add and delete files" });
    await enter(made.box);
    expect(made.to.make).toHaveBeenCalledWith("bucket", "uploads", { x: 10, y: 20 }, { service: "svc_web", kind: "bucket", access: "write" }, undefined);
    cleanup();
    open({ ...from, services: [{ ...services[0], link_access: undefined }] });
    expect(await screen.findByText("web can read, write and delete files in assets.")).toBeTruthy();
    expect(screen.queryByRole("radio")).toBeNull();
  });

  it("counts a database that's still being made as here, and makes no second one", async () => {
    const link = vi.spyOn(workspace, "updateStaged").mockReturnValue(undefined);
    const staged: Staged[] = [{ id: "stg_1", kind: "postgres", name: "shop-db", x: 0, y: 0, phase: "creating" }];
    const { box } = open({ staged });
    type(box, "acme/reports");
    expect(await screen.findByRole("button", { name: /Connects to shop-db/ })).toBeTruthy();
    cleanup();
    const { to, box: plus } = open({ staged, app: true, adding: { from: "service:svc_web" } });
    await enter(plus);
    expect(link).toHaveBeenCalledWith("prj_1", "stg_1", { link: { service: "svc_web", kind: "postgres" } });
    expect(to.make).not.toHaveBeenCalled();
  });

  it("adds a bucket made again under the name of a deleted one, whose card is still there", async () => {
    const { to, box } = open({ loose: [view("bucket", "logs", "logs")], cards: [{ ...placed("bucket", "logs", 0), deleted: true }] });
    type(box, "logs");
    await enter(box);
    expect(to.place).toHaveBeenCalledWith(expect.objectContaining({ kind: "bucket", ref: "logs" }), { x: 10, y: 20 });
  });

  it("leads what people call an app to their own code, and deploys no image that was only guessed", async () => {
    for (const word of ["service", "app", "website", "backend", "api"]) {
      const { box } = open({ loose: [view("bucket", "app-logs", "app-logs")] });
      type(box, word);
      await enter(box);
      expect(box.placeholder).toBe("Find a repository, or paste a link or an image");
      expect(await screen.findByRole("button", { name: /acme\/reports/ })).toBeTruthy();
      cleanup();
    }
    const { box } = open();
    type(box, "whoami");
    expect(screen.getByText("Image from Docker Hub, if Docker has one by this name")).toBeTruthy();
    await enter(box);
    expect(appsApi.create).not.toHaveBeenCalled();
    fireEvent.keyDown(box, { key: "ArrowDown" });
    await enter(box);
    await waitFor(() => expect(appsApi.create).toHaveBeenCalled());
    expect(vi.mocked(appsApi.create).mock.calls[0][0].source).toMatchObject({ kind: "image", image: "whoami" });
  });

  it("asks which of two databases, and deploys nothing until that's said", async () => {
    const { box } = open({ stores: ["main", "ledger"] });
    type(box, "acme/reports");
    const which = await screen.findByRole("radiogroup", { name: "Which Postgres" });
    await enter(box);
    expect(appsApi.create).not.toHaveBeenCalled();
    fireEvent.click(within(which).getByRole("radio", { name: "ledger" }));
    await enter(box);
    await waitFor(() => expect(appsApi.create).toHaveBeenCalled());
    expect(vi.mocked(appsApi.create).mock.calls[0][0].links).toEqual([{ kind: "postgres", ref: "proj_ledger" }]);
  });

  it("offers nothing this person would be refused", async () => {
    const { box } = open({ stores: ["main"], may: { ...everything, arranges: false, makes: (kind) => kind === "service" || kind === "redis", lends: () => false } });
    expect(screen.queryByRole("button", { name: "Postgres" })).toBeNull();
    expect(screen.getByRole("button", { name: "Redis" })).toBeTruthy();
    type(box, "acme/reports");
    expect(await screen.findByText("Admins connect main")).toBeTruthy();
    await enter(box);
    await waitFor(() => expect(appsApi.create).toHaveBeenCalled());
    expect(vi.mocked(appsApi.create).mock.calls[0][0].links ?? []).toEqual([]);
    cleanup();
    // It isn't called unknown: they learn whose it is to make.
    const developer = open({ may: { ...everything, makes: (kind) => kind === "redis" } });
    type(developer.box, "service");
    expect(screen.getByText("Only an admin of shop can add apps.")).toBeTruthy();
  });

  it("takes any MCP server, by its address or in its form, and not only those roll knows", async () => {
    const mcp = () => open({ kinds: ["redis", "repo", "mcp_upstream"], adding: { scope: "mcp" } });
    const { to } = mcp();
    fireEvent.click(screen.getByRole("button", { name: /Another MCP server/ }));
    await waitFor(() => expect(to.sheet).toHaveBeenCalledWith({ server: {} }, { x: 10, y: 20 }));
    cleanup();
    const again = mcp();
    type(again.box, "tools.acme.com:84433");
    expect(screen.getByRole("button", { name: /Another MCP server/ })).toBeTruthy();
    type(again.box, "tools.acme.com:8443/mcp");
    await enter(again.box);
    await waitFor(() => expect(again.to.sheet).toHaveBeenCalledWith({ server: { url: "https://tools.acme.com:8443/mcp", name: "tools" } }, { x: 10, y: 20 }));
  });

  it("takes what signs in off a pasted link, however it's written, and leaves every other as it is", () => {
    const pasted = (scope: "mcp" | "repo", link: string) => {
      cleanup();
      const { box } = open({ kinds: ["redis", "repo", "mcp_upstream"], adding: { scope } });
      fireEvent.paste(box, { clipboardData: { getData: () => link } });
      return box.value;
    };
    for (const secret of ["tom:not_a_real", "tom:not@a_real", "tom:not#a_real", "tom:not?a_real", "tom:12#a_real", "tom@acme.com:not#a_real", "not_a_real"]) {
      expect(pasted("repo", `https://${secret}@github.com/acme/shop`)).toBe("https://github.com/acme/shop");
      expect(pasted("mcp", `https://${secret}@mcp.acme.com/v1`)).toBe("https://mcp.acme.com/v1");
      expect(pasted("mcp", `${secret}@mcp.acme.com`)).toBe("mcp.acme.com");
    }
    for (const end of ["", "?email=a@b.c", " and more"]) expect(pasted("mcp", "https://tom:not#a_real@mcp.acme.com" + end)).toBe("https://mcp.acme.com" + end);
    for (const link of ["https://mcp.acme.com?email=a@b.c", "https://mcp.acme.com:8443?email=a@b.c", "https://mcp.acme.com:8443/a@b", "https://mcp.acme.com/@tom/v1"]) expect(pasted("mcp", link)).toBe(link);
    for (const link of ["ssh://git@github.com/acme/shop", "git@github.com:acme/shop.git"]) expect(pasted("repo", link)).toBe(link);
  });

  it("offers nothing that needs an app where none run, and a repository is a card", async () => {
    const add = vi.spyOn(projectRepos, "addRepo").mockImplementation(async (_, pick) => (pick.type === "existing" ? pick.repo : ({ full_name: "acme/new" } as Repo)));
    const { to, box } = open({ kinds: ["redis", "repo"] });
    expect(screen.queryByRole("button", { name: /Function|Folder|Compose|Templates/ })).toBeNull();
    expect(screen.getByText("Postgres and apps aren't available here yet.")).toBeTruthy();
    expect(screen.getByRole("button", { name: ".env file" })).toBeTruthy();
    type(box, "nginx:1.27");
    expect(screen.getByText(/^Nothing called nginx:1.27\. A Git link works too\.$/)).toBeTruthy();
    type(box, "postgres");
    expect(screen.getByText("Postgres isn't available here yet.")).toBeTruthy();
    type(box, "https://github.com/acme/billing");
    await enter(box);
    await waitFor(() => expect(add).toHaveBeenCalledWith("prj_1", { type: "git", url: "https://github.com/acme/billing" }, "acme", { x: 10, y: 20 }));
    cleanup();
    // Everybody's own code is the first thing offered.
    const again = open({ kinds: ["redis", "repo"] });
    fireEvent.click(await screen.findByRole("button", { name: /acme\/reports/ }));
    await waitFor(() => expect(again.to.repo).toHaveBeenCalledWith(expect.objectContaining({ full_name: "acme/reports" })));
    expect(to.app).not.toHaveBeenCalled();
    expect(appsApi.plan).not.toHaveBeenCalled();
    cleanup();
    open({ kinds: ["redis", "repo"], adding: { pasted: "services:\n  web:\n    image: nginx\n" } });
    expect(await screen.findByText("That makes an app, and this roll doesn't run apps.")).toBeTruthy();
  });

  it("shows a pasted .env by its names only, and never writes over what's there", async () => {
    const { box } = open({ adding: { pasted: "STRIPE_SECRET_KEY=sk_live_not_a_real_one\nLOG_LEVEL=not_a_real_level\n" } });
    expect(await screen.findByText("STRIPE_SECRET_KEY")).toBeTruthy();
    expect(document.body.innerHTML).not.toContain("not_a_real");
    expect(box.value).toBe("");
    fireEvent.click(screen.getByRole("button", { name: /Staging/ }));
    await waitFor(() => expect(vars.write).toHaveBeenCalled());
    expect(vars.write.mock.calls[0][0]).toMatchObject([{ env: "staging", ops: [{ op: "set", key: "STRIPE_SECRET_KEY", value: "sk_live_not_a_real_one" }] }]);
  });

  it("says what a file lets its apps do with a bucket's files before it's added", async () => {
    const web = { id: "svc_web", name: "web", source: { kind: "image", image: "nginx" }, run: {}, link_access: ["bucket"], environments: [{ name: "production", active: { id: "dep_1" } }] } as unknown as Service;
    const app = { source: { kind: "image", image: "nginx" }, branch: null, run: {}, links: [{ kind: "bucket", name: "assets" }], variables: {}, generate: [], ask: [] };
    const file = (apps: string[], access?: string) => vi.spyOn(appsApi, "importProject").mockResolvedValue({ roll_toml: "", notes: [], apps: Object.fromEntries(apps.map((n) => [n, app])), databases: { assets: { kind: "bucket", access } } } as unknown as ProjectImport);
    vi.spyOn(storageApi, "buckets").mockResolvedValue([{ name: "assets" }] as never);
    vi.spyOn(appsApi, "services").mockResolvedValue([web]);
    const links = vi.spyOn(appsApi, "links").mockResolvedValue([]);
    vi.mocked(appsApi.create).mockImplementation(async ({ name }) => ({ ...web, id: "svc_" + name, name }));
    const from = { kinds: ["service", "bucket"], cards: [placed("bucket", "assets", 1)], adding: { pasted: "[apps.api]\n" } };
    file(["api", "worker"], "write");
    const { box } = open(from);
    expect(await screen.findByText("api and worker can read, add and delete files in assets.")).toBeTruthy();
    // Enter held since before that was there doesn't add it.
    await act(async () => void fireEvent.keyDown(box, { key: "Enter", repeat: true }));
    expect(appsApi.create).not.toHaveBeenCalled();
    await enter(box);
    await waitFor(() => expect(vi.mocked(appsApi.create).mock.calls.map(([b]) => b.links)).toEqual(Array(2).fill([{ kind: "bucket", ref: "assets", access: "write" }])));
    cleanup();
    // Less ends the key of what runs.
    file(["web"], "read");
    links.mockResolvedValue([{ kind: "bucket", ref: "assets", prefix: "", vars: [], access: "write" }] as never);
    open(from);
    expect(await screen.findByText("web can read files in assets. The running app loses the bucket until its next deploy.")).toBeTruthy();
    cleanup();
    // Who may not let it write in one that's made reads who can, and nothing twice.
    file(["api"]);
    vi.spyOn(workspaceApi, "can").mockResolvedValue({ project: { can: ["read", "write"], ask: [] }, resources: {} } as never);
    open({ ...from, cards: [] });
    expect(await screen.findByText(/^api: only reads files in assets\. An admin/)).toBeTruthy();
    expect(screen.queryByText(/^api can read/)).toBeNull();
  });

  it("takes the next name when a deleted app still has it", async () => {
    vi.mocked(appsApi.create).mockRejectedValueOnce(new ApiError("a deleted service named reports holds the name", 409, "name_taken"));
    const { to, box } = open();
    type(box, "acme/reports");
    await screen.findByText(/FastAPI/);
    await enter(box);
    await waitFor(() => expect(to.app).toHaveBeenCalled());
    expect(vi.mocked(appsApi.create).mock.calls.map(([made]) => made.name)).toEqual(["reports", "reports-2"]);
  });

  it("says who can add it when this person may not", async () => {
    vi.mocked(appsApi.create).mockRejectedValue(new ApiError("your roles can't write apps", 403, "forbidden"));
    open();
    await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Function" })));
    expect((await screen.findByRole("alert")).textContent).toBe("Function Ask an admin of shop to add this.");
  });

  it("says that GitHub's repositories are missing when it didn't answer, also while somebody looks for one, and asks again", async () => {
    Object.assign(git, { owners: [{}], hub: { at: "failed", problem: "GitHub didn't answer; try again shortly" } });
    const { box } = open();
    await screen.findByTitle("acme/reports");
    expect(screen.getByText("GitHub didn't answer. Its repositories aren't in this list.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(git.reload).toHaveBeenCalledTimes(1);
    type(box, "billing-of-theirs");
    expect(screen.getByText("GitHub didn't answer. Its repositories aren't in this list.")).toBeTruthy();
    cleanup();
    Object.assign(git, { hub: { at: "failed", problem: "GitHub didn't accept roll's sign-in", refusedSince: 1_798_000_000 } });
    open();
    fireEvent.click(await screen.findByRole("button", { name: "Connect again" }));
    expect(git.connect).toHaveBeenCalledTimes(1);
  });

  it("says what went wrong where it was asked, and stays open", async () => {
    vi.mocked(appsApi.create).mockRejectedValue(new Error("the plan runs 12 apps, and has 12"));
    const { box, close } = open();
    type(box, "acme/reports");
    await screen.findByText(/FastAPI/);
    await enter(box);
    expect(await screen.findByText("The plan runs 12 apps, and has 12.")).toBeTruthy();
    expect(close).not.toHaveBeenCalled();
  });

  it.each([
    [new ApiError("not_found", 404), "roll can't find acme/reports any more. It may have been renamed or closed to roll.", "404 not_found"],
    [new ApiError("acme/reports: repository acme/reports not found", 400), "roll can't find acme/reports any more. It may have been renamed or closed to roll.", "acme/reports: repository acme/reports not found"],
    [new ApiError("internal error (ref k3v9)", 500), "roll couldn't read acme/reports just now.", "500 internal error (ref k3v9)"],
  ])("says in a sentence why a repository can't be read, keeps the exact answer folded, and reads it again", async (e, says, exact) => {
    vi.mocked(appsApi.plan).mockRejectedValueOnce(e);
    const { box } = open();
    type(box, "acme/reports");
    expect(await screen.findByText(says)).toBeTruthy();
    expect(screen.queryByText(exact)).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "The exact error" }));
    expect(screen.getByText(exact)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByText(/FastAPI · port 8000/)).toBeTruthy();
    expect(screen.queryByText(says)).toBeNull();
  });
});
