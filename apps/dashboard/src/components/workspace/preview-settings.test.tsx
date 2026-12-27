import { fireEvent, render, screen, within } from "@testing-library/react";
import { useState } from "react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { previewsApi, type PreviewSettings } from "@/lib/previews-api";
import { PreviewSettingsDialog } from "./preview-settings";

vi.mock("@/lib/previews-api", async (orig) => {
  const real = await orig<typeof import("@/lib/previews-api")>();
  const never = () => new Promise<never>(() => {});
  return { ...real, previewsApi: { ...real.previewsApi, putSettings: vi.fn(), bypass: vi.fn(never), hooks: vi.fn(never), maskSuggestions: vi.fn(never), suggest: vi.fn(never), flows: vi.fn(never), subsetEstimate: vi.fn(never), seedBase: vi.fn() } };
});

const settings = {
  enabled: true,
  branches: ["*"],
  drafts: false,
  manual: false,
  paths: [],
  ignore_paths: [],
  resources: {},
  data: "branch",
  reset_every_hours: 0,
  sleep_after_s: 900,
  ttl_hours: 168,
  max_previews: 10,
  max_bytes: 0,
  max_usd_month: 0,
  secrets: { base: "development", allow_production: false },
  env: {},
  env_for: {},
  github: { comment: true, status: true, deployment: true },
  checks: { screenshot: true, budget: { load_ms: 0, bytes: 0, lcp_ms: 0, cls: 0 }, logins: { admin: { page: "/login", steps: [{ type: ["#pw", "***"] }, { press: "Enter" }] } } },
  access: "link",
  feedback: true,
  note_mail: true,
  warm: true,
  seed: null,
  masking: {},
} as PreviewSettings;

/** Each service's sign-in for its flows is in the previews settings as roll answers it (a typed
 * value of its own as "***"), and saving sends `checks.logins` with it, a new service's too. */
it("saves a sign-in for another service's flows", async () => {
  vi.mocked(previewsApi.putSettings).mockResolvedValue(settings);
  render(<PreviewSettingsDialog projectId="prj_1" resources={[]} names={new Map()} settings={settings} open onClose={() => {}} onSaved={() => {}} />);
  const field = screen.getByRole("textbox", { name: "Flows' sign-ins" });
  expect(JSON.parse((field as HTMLTextAreaElement).value)).toEqual(settings.checks.logins);
  const logins = { ...settings.checks.logins, api: { page: "/session", steps: [{ type: ["#token", "$API_TOKEN"] }] } };
  fireEvent.change(field, { target: { value: JSON.stringify(logins) } });
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  expect(vi.mocked(previewsApi.putSettings).mock.calls[0][1].checks?.logins).toEqual(logins);
});

/** Somebody else may save other rules while the form is open: a save sends what was changed in it and nothing
 * else, though roll leaves out empty rules and the form has a field for each. Untouched, there's nothing to save. */
it("sends only the rules that were changed", async () => {
  vi.mocked(previewsApi.putSettings).mockReset().mockResolvedValue(settings);
  render(<PreviewSettingsDialog projectId="prj_1" resources={[]} names={new Map()} settings={settings} open onClose={() => {}} onSaved={() => {}} />);
  const save = screen.getByRole("button", { name: "Save" });
  expect(save).toBeDisabled();
  fireEvent.change(screen.getByRole("spinbutton", { name: /^Delete after/ }), { target: { value: "240" } });
  fireEvent.change(screen.getByRole("textbox", { name: /^API document/ }), { target: { value: "/openapi.json" } });
  await userEvent.click(save);
  expect(vi.mocked(previewsApi.putSettings).mock.calls).toEqual([["prj_1", { ttl_hours: 240, checks: { openapi: "/openapi.json" } }]]);
});

/** What roll says of rules it saved (a mask that shows more than the database's own, which stays)
 * is read before the form closes. */
it("stays open on what roll said of the saved rules", async () => {
  vi.mocked(previewsApi.putSettings).mockReset().mockResolvedValue({ ...settings, warnings: ["masking: nosql:shop: that stays hidden: app.users.email"] });
  const onClose = vi.fn();
  render(<PreviewSettingsDialog projectId="prj_1" resources={[]} names={new Map()} settings={settings} open onClose={onClose} onSaved={() => {}} />);
  fireEvent.change(screen.getByRole("spinbutton", { name: /^Delete after/ }), { target: { value: "240" } });
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  expect((await screen.findByRole("status")).textContent).toContain("that stays hidden: app.users.email");
  expect(onClose).not.toHaveBeenCalled();
});

/** What a spent budget does is chosen beside the budget: nothing to choose with no budget, and
 * "Put previews to sleep" saves `budget_action: "sleep"` with it, saying what stops. */
it("saves what a spent budget does beside the budget", async () => {
  vi.mocked(previewsApi.putSettings).mockReset().mockResolvedValue(settings);
  render(<PreviewSettingsDialog projectId="prj_1" resources={[]} names={new Map()} settings={settings} open onClose={() => {}} onSaved={() => {}} />);
  const action = screen.getByRole("combobox", { name: /^When it's spent/ });
  expect(action).toBeDisabled();
  expect(action).toHaveValue("notify");
  fireEvent.change(screen.getByRole("spinbutton", { name: /^Monthly budget/ }), { target: { value: "50" } });
  await userEvent.selectOptions(action, "Put previews to sleep");
  screen.getByText(/^Running previews go to sleep, and flows, other browsers' runs and warm-ups wait/);
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  const sent = vi.mocked(previewsApi.putSettings).mock.calls[0][1];
  expect([sent.max_usd_month, sent.budget_action]).toEqual([50, "sleep"]);
});

/** A preview's database can come from Neon instead of roll's Postgres: "Database: Neon" asks for
 * the Neon project, its parent branch and the key's place in roll secrets, and saves `database`. */
it("saves a database from Neon", async () => {
  vi.mocked(previewsApi.putSettings).mockReset().mockResolvedValue(settings);
  render(<PreviewSettingsDialog projectId="prj_1" resources={[]} names={new Map()} settings={settings} open onClose={() => {}} onSaved={() => {}} />);
  expect(screen.queryByRole("textbox", { name: /^Neon project/ })).toBeNull();
  await userEvent.click(screen.getByRole("radio", { name: "Neon" }));
  fireEvent.change(screen.getByRole("textbox", { name: /^Neon project/ }), { target: { value: "wispy-pond-1" } });
  fireEvent.change(screen.getByRole("textbox", { name: /^Parent branch/ }), { target: { value: "br-main-1" } });
  fireEvent.change(screen.getByRole("textbox", { name: /^API key/ }), { target: { value: "roll://development/NEON_API_KEY" } });
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  expect(vi.mocked(previewsApi.putSettings).mock.calls[0][1].database).toEqual({ provider: "neon", project: "wispy-pond-1", parent: "br-main-1", key: "roll://development/NEON_API_KEY" });
});

/** `seed.base` has a switch and its inputs beside the seed, and a save with it on says what roll
 * says would stop it beside the switch, in the form left open on the saved rules: by the
 * resource's name here, and never that a preview will use it. */
it("says what would stop a seeded base when it's saved", async () => {
  const seed = { image: "postgres:18-alpine", run: "psql -f seed/data.sql", timeout_s: 600, memory_mb: 1024 };
  // What roll answers a save with: the rules as it keeps them (here, its own word on the branches).
  const based = { ...settings, branches: ["main"], seed: { ...seed, base: true, inputs: ["seed/data.sql"] } };
  vi.mocked(previewsApi.putSettings).mockReset().mockResolvedValue(based);
  vi.mocked(previewsApi.seedBase).mockResolvedValue({
    on: true,
    stops: [{ code: "kind", resource: "redis:rdb_1", why: "redis:rdb_1's branches can't be branched from a seeded base" }],
    notes: [{ code: "input_missing", repo: "acme/web", path: "seed/data.sql", why: "seed/data.sql isn't a file" }],
    repos: [{ repo: "acme/web", head: "cs_1" }],
  });
  const onClose = vi.fn();
  const redis = { kind: "redis", ref: "rdb_1" } as Parameters<typeof PreviewSettingsDialog>[0]["resources"][number];
  function Page() {
    const [saved, setSaved] = useState<PreviewSettings>({ ...settings, seed });
    return <PreviewSettingsDialog projectId="prj_1" resources={[redis]} names={new Map([["redis:rdb_1", "cache"]])} settings={saved} open onClose={onClose} onSaved={setSaved} />;
  }
  render(<Page />);
  expect(screen.queryByRole("textbox", { name: "Seed inputs" })).toBeNull();
  await userEvent.click(screen.getByRole("switch", { name: /Seed once, branch many/ }));
  await userEvent.type(screen.getByRole("textbox", { name: "Seed inputs" }), "seed/data.sql");
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  expect(vi.mocked(previewsApi.putSettings).mock.calls[0][1].seed).toEqual(based.seed);

  const said = within(await screen.findByRole("status"));
  said.getByText(/^Saved\. As the saved rules stand, no preview would branch from a seeded base:/);
  said.getByText(/^cache \(Redis\) can't be branched from a seeded base .* Set it to Skip under Data/);
  said.getByText(/^seed\/data\.sql isn't a file at the head of acme\/web's default branch/);
  expect(onClose).not.toHaveBeenCalled();
  // The form stays, starting again on the rules as roll saved them.
  expect(screen.getByRole("switch", { name: /Seed once, branch many/ })).toHaveAttribute("aria-checked", "true");
  expect(screen.getByRole("textbox", { name: /^Branches/ })).toHaveValue("main");
});

/** OAuth sign-ins by provider: a row of the "By provider" list saves as `oauth_callback_paths`
 * (the host lowercased), and an untouched form sends no map at all. */
it("saves an OAuth provider's own callback path", async () => {
  vi.mocked(previewsApi.putSettings).mockReset().mockResolvedValue(settings);
  render(<PreviewSettingsDialog projectId="prj_1" resources={[]} names={new Map()} settings={settings} open onClose={() => {}} onSaved={() => {}} />);
  const list = screen.getByRole("group", { name: "By provider" });
  await userEvent.click(within(list).getByRole("button", { name: "Add a provider" }));
  fireEvent.change(within(list).getByRole("textbox", { name: "Provider host" }), { target: { value: " GitHub.com " } });
  fireEvent.change(within(list).getByRole("textbox", { name: "App path" }), { target: { value: "/auth/github/callback" } });
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  expect(vi.mocked(previewsApi.putSettings).mock.calls[0][1].oauth_callback_paths).toEqual({ "github.com": "/auth/github/callback" });
});
