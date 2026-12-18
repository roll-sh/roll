import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { request, T0 } from "@/test/bots";

const bots = vi.hoisted(() => ({ answer: vi.fn(), profile: vi.fn(), forgetProfileEntry: vi.fn(), confirmProfileEntry: vi.fn(), setProfileSettings: vi.fn() }));
vi.mock("@/lib/bots-api", async (orig) => ({ ...(await orig()), viewerBots: bots }));
vi.mock("@/lib/bots-live", async (orig) => ({ ...(await orig()), useBotStream: () => true }));
const secret = vi.hoisted(() => ({ saveProfileSecret: vi.fn() }));
vi.mock("@/lib/profile-secret", () => secret);

const { ProfileSecretForm } = await import("./space-cards");
const { BotsKeep } = await import("./my-profile");

beforeEach(() => {
  bots.answer.mockReset();
  secret.saveProfileSecret.mockReset().mockResolvedValue(undefined);
});

it("puts a profile secret's value into the person's own secrets, and tells roll code only that it's saved", async () => {
  const r = { ...request({ kind: "approval", title: "Save NPM_TOKEN to your own secrets", options: [{ id: "saved", label: "Save", primary: true }, { id: "decline", label: "Don't save", primary: false }] }), profile_secret: { name: "NPM_TOKEN", project: "prj_me", environment: "profile", command: "roll secrets set NPM_TOKEN --project prj_me --env profile" } };
  bots.answer.mockResolvedValue({ ...r, state: "answered", answer: { option: "saved", text: null } });
  const saved = vi.fn();
  render(<ProfileSecretForm request={r} owner="ada" onSaved={saved} />);
  await userEvent.type(screen.getByLabelText("Value of NPM_TOKEN"), "npm_s3cret");
  await userEvent.click(screen.getByRole("button", { name: "Save" }));
  expect(secret.saveProfileSecret).toHaveBeenCalledExactlyOnceWith(r.profile_secret, "npm_s3cret");
  expect(bots.answer).toHaveBeenCalledExactlyOnceWith("ada", r.id, { option: "saved", text: null });
  expect(JSON.stringify(bots.answer.mock.calls)).not.toContain("npm_s3cret");
  expect(saved).toHaveBeenCalled();
});

it("forgets what a bot kept for the person with one press", async () => {
  const pnpm = { id: "ppf_1", kind: "preference" as const, text: "I prefer pnpm", source: { kind: "bot" as const, bot: "acme/rev", turn: "btn_1" }, pending: false, created_at: T0, updated_at: T0 };
  bots.profile.mockResolvedValue({ preferences: [pnpm], notes: [], other_bots: true, secrets: null });
  bots.forgetProfileEntry.mockResolvedValue(null);
  render(<BotsKeep handle="ada" />);
  const prefs = await screen.findByRole("list", { name: "Preferences" });
  expect(within(prefs).getByText("Saved by @rev", { exact: false })).toBeInTheDocument();
  await userEvent.click(within(prefs).getByRole("button", { name: "Forget" }));
  expect(bots.forgetProfileEntry).toHaveBeenCalledExactlyOnceWith("ppf_1");
  expect(screen.queryByText("I prefer pnpm")).toBeNull();
});

it("keeps what a bot asked to remember only when the person says so", async () => {
  const short = { id: "ppf_2", kind: "preference" as const, text: "Short PRs", source: { kind: "bot" as const, bot: "acme/rev", turn: "btn_1" }, pending: true, created_at: T0, updated_at: T0 };
  bots.profile.mockResolvedValue({ preferences: [short], notes: [], other_bots: true, secrets: null });
  bots.confirmProfileEntry.mockResolvedValue({ ...short, pending: false });
  render(<BotsKeep handle="ada" />);
  const prefs = await screen.findByRole("list", { name: "Preferences" });
  expect(within(prefs).getByText(/Waiting for you/)).toBeInTheDocument();
  await userEvent.click(within(prefs).getByRole("button", { name: "Keep" }));
  expect(bots.confirmProfileEntry).toHaveBeenCalledExactlyOnceWith("ppf_2");
  await waitFor(() => expect(within(prefs).queryByText(/Waiting for you/)).toBeNull());
});

const code = vi.hoisted(() => ({ githubAuthorize: vi.fn(), githubInstall: vi.fn(), githubRepos: vi.fn() }));
vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig()), codeApi: code }));
const trip = vi.hoisted(() => ({ leaveFor: vi.fn() }));
vi.mock("@/lib/github-trip", async (orig) => ({ ...(await orig()), leaveFor: trip.leaveFor }));

it("sends the person to GitHub with the card, so coming back to this chat wakes the bot", async () => {
  const { GithubConnectCard } = await import("./github-cards");
  const r = {
    ...request({ id: "brq_gh", kind: "github", title: "Connect GitHub so @scribe can import repos", options: [{ id: "done", label: "Done, carry on", primary: true }, { id: "decline", label: "Not now", primary: false }] }),
    github: { action: "connect" as const, reason: "not_connected" as const, owner: "ada", repo: null },
  };
  code.githubAuthorize.mockResolvedValue({ url: "https://github.com/login/oauth/authorize?state=s" });
  window.history.pushState({}, "", "/dashboard/bots/acme/scribe");
  const answering = { request: r, text: "", setText: () => {}, busy: null, error: null, errorCode: null, answer: vi.fn(), onKey: () => {} };
  render(<GithubConnectCard request={r} handle="scribe" answering={answering} />);
  await userEvent.click(screen.getByRole("button", { name: "Connect GitHub" }));
  await waitFor(() => expect(trip.leaveFor).toHaveBeenCalled());
  expect(code.githubAuthorize).toHaveBeenCalledExactlyOnceWith("ada", "/dashboard/bots/acme/scribe", "brq_gh");
  expect(trip.leaveFor).toHaveBeenCalledWith("https://github.com/login/oauth/authorize?state=s");
  expect(answering.answer).not.toHaveBeenCalled();
});

it("lets the person pick one of their own repositories for an org's bot, and answers the card with it", async () => {
  const { GithubPickCard } = await import("./github-cards");
  const r = {
    ...request({ id: "brq_pick", kind: "github", title: "Pick a GitHub repository for @rev", options: [{ id: "pick", label: "Pick a repository", primary: true }, { id: "decline", label: "Not now", primary: false }] }),
    github: { action: "pick" as const, reason: null, owner: "ada", repo: null },
  };
  const repo = (full_name: string, can_import: boolean) => ({ owner: full_name.split("/")[0], name: full_name.split("/")[1], full_name, private: true, default_branch: "main", pushed_at: T0, installation_id: 1, can_import, connected_repo: null });
  code.githubRepos.mockResolvedValue({ installations: [], repos: [repo("ada/shop", true), repo("ada/docs", true), repo("acme/readonly", false)], install_url: null, truncated: false });
  bots.answer.mockResolvedValue({ ...r, state: "answered", answer: { option: "pick", text: "ada/shop" } });
  const picked = vi.fn();
  const answering = { request: r, text: "", setText: () => {}, busy: null, error: null, errorCode: null, answer: vi.fn(), onKey: () => {} };
  render(<GithubPickCard request={r} handle="rev" owner="acme" answering={answering} onPicked={picked} />);
  await userEvent.click(screen.getByRole("button", { name: "Choose…" }));
  const list = await screen.findByRole("list", { name: "Your GitHub repositories" });
  await within(list).findByText("ada/shop");
  expect(within(list).queryByText("acme/readonly")).toBeNull();
  await userEvent.type(screen.getByRole("textbox", { name: "Find a repository" }), "sho");
  expect(within(list).queryByText("ada/docs")).toBeNull();
  await userEvent.click(within(list).getByText("ada/shop"));
  expect(bots.answer).toHaveBeenCalledExactlyOnceWith("acme", "brq_pick", { option: "pick", text: "ada/shop" });
  await waitFor(() => expect(picked).toHaveBeenCalled());
});

it("closes the picker on Escape without closing the panel around it, and gives focus back to Choose", async () => {
  const { RepoPicker } = await import("./github-cards");
  const r = { ...request({ id: "brq_pick", kind: "github" }), github: { action: "pick" as const, reason: null, owner: "ada", repo: null } };
  code.githubRepos.mockResolvedValue({ installations: [], repos: [], install_url: null, truncated: false });
  // The teammate panel closes on an Escape nothing else took (teammate-host.tsx).
  const panelCloses = vi.fn();
  render(
    <div onKeyDown={(e) => e.key === "Escape" && !e.defaultPrevented && panelCloses()}>
      <RepoPicker request={r} owner="acme" />
    </div>,
  );
  await userEvent.click(screen.getByRole("button", { name: "Choose…" }));
  await screen.findByRole("textbox", { name: "Find a repository" });
  await userEvent.keyboard("{Escape}");
  expect(screen.queryByRole("textbox", { name: "Find a repository" })).toBeNull();
  expect(panelCloses).not.toHaveBeenCalled();
  expect(screen.getByRole("button", { name: "Choose…" })).toHaveFocus();
});
