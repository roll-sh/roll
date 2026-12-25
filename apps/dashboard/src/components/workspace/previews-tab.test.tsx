import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { MarkStateProvider } from "@/components/mark-state";
import { appsApi } from "@/lib/apps-api";
import { codeApi } from "@/lib/code-api";
import { previewsApi, type Preview, type PreviewSettings } from "@/lib/previews-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import { ProjectPreviews } from "./previews";

vi.mock("@/lib/previews-api", async (orig) => {
  const real = await orig<typeof import("@/lib/previews-api")>();
  const fns = Object.fromEntries(Object.keys(real.previewsApi).map((k) => [k, vi.fn()]));
  return { ...real, previewsApi: fns };
});

vi.mock("@/lib/apps-api", async (orig) => {
  const real = await orig<typeof import("@/lib/apps-api")>();
  return { ...real, appsApi: { ...real.appsApi, services: vi.fn(), environments: vi.fn(), promote: vi.fn(), openShell: vi.fn() } };
});

// xterm.js draws on a canvas jsdom hasn't: the terminal says which session it shows.
vi.mock("@/components/terminal-screen", () => ({ TerminalScreen: ({ session }: { session: string }) => <div>terminal {session}</div> }));

vi.mock("@/lib/code-api", async (orig) => {
  const real = await orig<typeof import("@/lib/code-api")>();
  return { ...real, codeApi: { ...real.codeApi, submitReview: vi.fn(), reviews: vi.fn(), blob: vi.fn(), createChange: vi.fn() } };
});

const api = vi.mocked(previewsApi);
const T = Date.now();

const project: WorkspaceProject = {
  id: "prj_shop",
  name: "shop",
  description: "",
  icon: null,
  created_at: T,
  resources: [
    { kind: "repo", ref: "acme/web", x: 48, y: 48, added_at: T },
    { kind: "postgres", ref: "pgp_main", x: 320, y: 48, added_at: T },
  ],
};

const preview: Preview = {
  id: "pv_abc",
  project: "prj_shop",
  slug: "pr482-shop",
  repo: "acme/web",
  change: "chg_1",
  number: 12,
  github_pr: 482,
  branch: "feat-x",
  title: "Checkout redesign",
  head: "a1b2c3d4e5f6",
  trusted: true,
  desired: "active",
  state: "ready",
  error: null,
  url: "https://web-pr482-shop.preview.roll.site",
  share_url: null,
  services: [{ name: "web", repo: "acme/web", url: "https://web-pr482-shop.preview.roll.site", share_url: null, revision: "a1b2", deployed: "a1b2", state: "running", error: null }],
  resources: [{ kind: "postgres", parent: "pgp_main", ref: "br_pv1", mode: "branch", state: "ready", error: null, bytes: 1 << 20, data: "real" }],
  cost: { sleeping_usd_month: 0.02, active_usd_hour: 0.01, month_to_date_usd: 0.4, bytes: 1 << 20 },
  last_reset_at: null,
  last_active_at: T,
  expires_at: null,
  created_by: "github",
  created_at: T,
  updated_at: T,
};

const settings = { enabled: true } as PreviewSettings;

beforeEach(() => {
  vi.clearAllMocks();
  api.list.mockResolvedValue([preview]);
  api.settings.mockResolvedValue(settings);
  api.usage.mockResolvedValue({ previews: 1, sleeping_usd_month: 0.02, active_usd_hour: 0.01, month_to_date_usd: 0.4, bytes: 1 << 20 });
  api.activity.mockResolvedValue([]);
  api.visitors.mockResolvedValue([]);
  api.vars.mockResolvedValue({ vars: {} });
  api.shares.mockResolvedValue([]);
  api.notes.mockResolvedValue({ notes: [] });
  api.webhooks.mockResolvedValue([]);
  api.restorePoints.mockResolvedValue({ points: [], max: 3 });
  api.mail.mockResolvedValue({ mail: [] });
  api.sessions.mockResolvedValue({ sessions: [], on: false, days: 3 });
  api.metrics.mockResolvedValue({ services: [] });
  api.errors.mockResolvedValue({ minutes: 60, groups: [] });
  api.errorCount.mockResolvedValue({ minutes: 60, count: 0 });
  api.hooks.mockResolvedValue({ hooks: [] });
  api.suggest.mockResolvedValue({ repos: [], why: null });
  // The sheet's full view: the list's item stands in where a test doesn't give one.
  api.get.mockRejectedValue(new Error("not in this test"));
  vi.mocked(appsApi.services).mockResolvedValue([]);
});

const view = () =>
  render(
    <MarkStateProvider>
      <ProjectPreviews project={project} inventory={new Map()} />
    </MarkStateProvider>,
  );

describe("the Previews tab", () => {
  it("puts a preview to sleep, then deletes it after the slug is typed, and the list follows", async () => {
    const u = userEvent.setup({ delay: null });
    view();
    const list = await screen.findByRole("list", { name: "Previews" });
    await u.click(within(list).getByRole("button", { name: "Checkout redesign: Ready" }));

    api.sleep.mockResolvedValue({ ...preview, state: "sleeping", services: [{ ...preview.services[0], state: "sleeping" }] });
    // The sheet loads on its first opening (previews.tsx).
    await u.click(await screen.findByRole("button", { name: "Sleep" }));
    expect(api.sleep).toHaveBeenCalledWith("pv_abc");
    expect(await within(list).findByRole("button", { name: "Checkout redesign: Asleep" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Wake" })).toBeInTheDocument();

    api.remove.mockResolvedValue({ ...preview, desired: "deleted", state: "deleting" });
    await u.click(screen.getByRole("button", { name: "Delete" }));
    const confirm = screen.getByRole("button", { name: "Delete preview" });
    expect(confirm).toBeDisabled();
    await u.type(screen.getByRole("textbox", { name: /to confirm/ }), "pr482-shop");
    await u.click(confirm);
    expect(api.remove).toHaveBeenCalledWith("pv_abc");
    expect(await within(list).findByRole("button", { name: "Checkout redesign: Deleting" })).toBeInTheDocument();
  });

  it("shows why the rules couldn't be read and no form with the defaults, until they are", async () => {
    const u = userEvent.setup({ delay: null });
    const why = "This project's preview rules were written by a newer roll. Try again in a few minutes.";
    api.settings.mockRejectedValueOnce(new Error(why));
    view();
    expect(await screen.findByRole("alert")).toHaveTextContent(why);
    await u.click(screen.getByRole("button", { name: "Rules" }));
    const rules = await screen.findByRole("dialog", { name: "Preview rules" });
    expect(within(rules).getByText(why)).toBeInTheDocument();
    expect(within(rules).queryByRole("switch")).toBeNull();
    await u.keyboard("{Escape}");
    await u.click(await screen.findByRole("button", { name: "Try again" }));
    await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
    expect(api.putSettings).not.toHaveBeenCalled();
  });

  it("lists a worker among a preview's services with nothing to open", async () => {
    const u = userEvent.setup({ delay: null });
    const jobs = { ...preview.services[0], name: "jobs", url: "", share_url: null, worker: true };
    api.list.mockResolvedValue([{ ...preview, services: [...preview.services, jobs] }]);
    view();
    const list = await screen.findByRole("list", { name: "Previews" });
    expect(within(list).getByRole("link", { name: "Open web" })).toHaveAttribute("href", "https://web-pr482-shop.preview.roll.site");
    // Its name, said to be a worker, in no link (React drops an empty href, so there'd be no link role to miss).
    expect(within(list).getByText("jobs").closest("a")).toBeNull();
    expect(within(list).getByText("worker")).toBeInTheDocument();
    await u.click(within(list).getByRole("button", { name: "Checkout redesign: Ready" }));
    expect(await screen.findByText("A worker: nothing to open. It runs while a web service is awake.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Open jobs on a phone" })).toBeNull();
    expect(screen.getByRole("button", { name: "Open web on a phone" })).toBeInTheDocument();
  });

  it("offers a repo's suggested [preview] in the empty state, and opens a change that adds it as you", async () => {
    const u = userEvent.setup({ delay: null });
    const toml = '[preview]\nimage = "node:22-slim"\nrun = "npm ci && npm start"\nport = 3000\n';
    api.list.mockResolvedValue([]);
    api.suggest.mockResolvedValue({ repos: [{ repo: "acme/web", toml, why: "next (node)", base: "cs_1" }], why: null });
    vi.mocked(codeApi.blob).mockResolvedValue({ bytes: new TextEncoder().encode("[checks.test]\nimage = \"node:22\"\nrun = \"npm test\"\n"), changeset: "cs_1" });
    vi.mocked(codeApi.createChange).mockResolvedValue({ number: 5 } as never);
    view();
    expect(await screen.findByText(/run = "npm ci && npm start"/)).toBeInTheDocument();
    await u.click(screen.getByRole("button", { name: "Add this to roll.toml" }));
    expect(codeApi.blob).toHaveBeenCalledWith("acme/web", "cs_1", "roll.toml");
    expect(codeApi.createChange).toHaveBeenCalledWith("acme/web", expect.objectContaining({
      title: "Add a preview to roll.toml",
      base: "cs_1",
      files: { "roll.toml": { content: `[checks.test]\nimage = "node:22"\nrun = "npm test"\n\n${toml}` } },
    }));
    expect(await screen.findByRole("link", { name: /Change #5 opened/ })).toHaveAttribute("href", "/acme/web/changes/5");
  });

  it("promotes a roll apps service's build to production after its name is typed", async () => {
    const u = userEvent.setup({ delay: null });
    vi.mocked(appsApi.services).mockResolvedValue([{ id: "svc_web", project: "prj_shop", name: "web" }] as never);
    vi.mocked(appsApi.environments).mockResolvedValue([{ name: "pv-abc", active: { id: "dep_1", revision: "a1b2", created_at: 1 } }] as never);
    vi.mocked(appsApi.promote).mockResolvedValue({} as never);
    view();
    const list = await screen.findByRole("list", { name: "Previews" });
    await u.click(within(list).getByRole("button", { name: "Checkout redesign: Ready" }));
    await u.click(await screen.findByRole("button", { name: "Promote web to production" }));
    const confirm = screen.getByRole("button", { name: "Promote to production" });
    expect(confirm).toBeDisabled();
    await u.type(screen.getByRole("textbox", { name: /to confirm/ }), "web");
    await u.click(confirm);
    expect(appsApi.promote).toHaveBeenCalledWith("svc_web", "production", "pv-abc", "dep_1");
    expect(await screen.findByText(/Promoting web to production/)).toBeInTheDocument();
    // A newer push deployed since the sheet opened: roll apps refuses (its `expect`), and the sheet says why.
    vi.mocked(appsApi.promote).mockRejectedValue(new Error("pv-abc runs dep_2 now, not dep_1"));
    await u.click(screen.getByRole("button", { name: "Promote web to production" }));
    await u.type(screen.getByRole("textbox", { name: /to confirm/ }), "web");
    await u.click(screen.getByRole("button", { name: "Promote to production" }));
    expect(await screen.findByText(/runs dep_2 now/)).toBeInTheDocument();
  });

  it("opens a service's shell where it runs: previews' for a roll.toml service, roll apps' on the pv- environment for one on roll apps", async () => {
    const u = userEvent.setup({ delay: null });
    const worker = { ...preview.services[0], name: "worker", url: "https://worker-pr482-shop.preview.roll.site" };
    api.list.mockResolvedValue([{ ...preview, services: [...preview.services, worker] }]);
    vi.mocked(appsApi.services).mockResolvedValue([{ id: "svc_web", project: "prj_shop", name: "web" }, { id: "svc_worker", project: "prj_shop", name: "worker" }] as never);
    // roll apps runs `web` in this preview (its pv- environment); its `worker` is production's only, and the preview's `worker` is roll.toml's.
    vi.mocked(appsApi.environments).mockImplementation(async (id: string) => (id === "svc_web" ? [{ name: "pv-abc" }, { name: "production" }] : [{ name: "production" }]) as never);
    api.openShell.mockResolvedValue({ id: "pvsh_1" });
    vi.mocked(appsApi.openShell).mockResolvedValue({ id: "sh_apps" });
    view();
    const list = await screen.findByRole("list", { name: "Previews" });
    await u.click(within(list).getByRole("button", { name: "Checkout redesign: Ready" }));
    await u.click(screen.getByRole("button", { name: "Shell" }));
    expect(await screen.findByText("roll apps ssh -s web -e pv-abc")).toBeInTheDocument();
    await u.selectOptions(screen.getByRole("combobox", { name: "Service" }), "worker");
    expect(screen.getByText("roll preview shell pv_abc -s worker")).toBeInTheDocument();
    await u.click(screen.getByRole("button", { name: "Open a shell" }));
    expect(api.openShell).toHaveBeenCalledWith("pv_abc", { service: "worker", cols: 80, rows: 24 });
    expect(await screen.findByText("terminal pvsh_1")).toBeInTheDocument();
    await u.click(screen.getByRole("button", { name: "Close the shell" }));
    await u.selectOptions(screen.getByRole("combobox", { name: "Service" }), "web");
    await u.click(screen.getByRole("button", { name: "Open a shell" }));
    expect(appsApi.openShell).toHaveBeenCalledWith("svc_web", "pv-abc", { cols: 80, rows: 24 });
    expect(await screen.findByText("terminal sh_apps")).toBeInTheDocument();
  });

  it("posts a note from the preview page's feedback button on the change, once, with the reviewer's own picture", async () => {
    const u = userEvent.setup({ delay: null });
    vi.mocked(codeApi.submitReview).mockResolvedValue({ id: "rv_9" } as never);
    api.attachScreen.mockResolvedValue({ note: "rv_9", crop_own: true });
    const shot = "rsc_abcdefghijklmnopqrstuvwx";
    const posted = vi.fn();
    render(
      <MarkStateProvider>
        <ProjectPreviews
          project={project}
          inventory={new Map()}
          open="pv_abc"
          feedback={{ path: "/checkout", selector: "button.pay", viewport: "1280x800", note: "The button is cut off", screen: shot }}
          onFeedbackPosted={posted}
        />
      </MarkStateProvider>,
    );
    await u.click(await screen.findByRole("button", { name: "Post on the pull request" }));
    expect(codeApi.submitReview).toHaveBeenCalledWith("chg_1", {
      verdict: "comment",
      body: expect.stringContaining("· `button.pay`\n\nThe button is cut off"),
    });
    expect(await screen.findByText(/Posted on the pull request/)).toBeInTheDocument();
    expect(api.attachScreen).toHaveBeenCalledWith("pv_abc", "rv_9", shot);
    expect(posted).toHaveBeenCalledOnce();
  });

  it("replies to and resolves a note from the preview page's buttons, on the preview", async () => {
    const u = userEvent.setup({ delay: null });
    vi.mocked(codeApi.reviews).mockResolvedValue([
      { id: "rv_1", body: "**Feedback on the preview** · `/`\n\nThe button is cut off", dismissed: false, created_at: 1, reviewer: { name: "ada" } },
      { id: "rv_2", body: "**Reply on the preview** · `rv_1`\n\nWhich width?", dismissed: false, created_at: 2, reviewer: { name: "bo" } },
    ] as never);
    vi.mocked(codeApi.submitReview).mockResolvedValue({} as never);
    api.resolveNote.mockResolvedValue({ resolved: "rv_1" });
    const done = vi.fn();
    render(
      <MarkStateProvider>
        <ProjectPreviews project={project} inventory={new Map()} open="pv_abc" resolve="rv_1" onFeedbackPosted={done} />
      </MarkStateProvider>,
    );
    expect(await screen.findByText("The button is cut off")).toBeInTheDocument();
    expect(screen.getByText("Which width?")).toBeInTheDocument();
    await u.type(screen.getByRole("textbox", { name: "Reply" }), "At 768");
    await u.click(screen.getByRole("button", { name: "Reply" }));
    expect(codeApi.submitReview).toHaveBeenCalledWith("chg_1", { verdict: "comment", body: "**Reply on the preview** · `rv_1`\n\nAt 768" });
    await u.click(screen.getByRole("button", { name: "Resolve" }));
    expect(api.resolveNote).toHaveBeenCalledWith("pv_abc", "rv_1");
    expect(await screen.findByText(/This note is resolved/)).toBeInTheDocument();
    expect(done).toHaveBeenCalledOnce();
  });
});
