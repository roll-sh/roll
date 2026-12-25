import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ApiError, type GithubRepoChoice } from "@/lib/code-api";
import type { RepoPick } from "@/lib/project-repos";
import type { WorkspaceState } from "@/lib/workspace-store";
import { api, resetApi } from "@/test/api";
import { RepoPicker } from "./repo-picker";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig<typeof import("@/lib/code-api")>()), ...(await import("@/test/api")).apiModule }));
vi.mock("@/lib/workspace-store", async (orig) => ({ ...(await orig<typeof import("@/lib/workspace-store")>()), useWorkspace: () => ({ projects: [] }) as unknown as WorkspaceState }));
const leaveFor = vi.fn<(url: string) => void>();
vi.mock("@/lib/github-trip", async (orig) => ({ ...(await orig<typeof import("@/lib/github-trip")>()), leaveFor: (url: string) => leaveFor(url) }));

/**
 * Importing from GitHub in the Add a repository list: one action at a time (Continue with GitHub,
 * then Install on GitHub when the App reaches nothing, then Import on each repository), every trip
 * to GitHub coming back to the same list; and a failed trip leaves a way out.
 */

const RETURN = "/dashboard/projects/p1?add=repo";
const choice = (over: Partial<GithubRepoChoice> = {}): GithubRepoChoice => ({
  owner: "acme",
  name: "app",
  full_name: "acme/app",
  private: true,
  default_branch: "main",
  pushed_at: 1,
  installation_id: 7,
  can_import: true,
  connected_repo: null,
  ...over,
});

beforeEach(() => {
  resetApi();
  leaveFor.mockReset();
  window.history.replaceState(null, "", "/dashboard/projects/p1");
  api.repos.mockResolvedValue([]);
  api.github.mockResolvedValue({ configured: true, app_slug: "roll-sh", install_url: "https://github.com/apps/roll-sh/installations/new", user_auth: true });
});

function picker() {
  const onPick = vi.fn<(p: RepoPick) => void>();
  render(<RepoPicker owner="ada" suggest="app" returnTo={RETURN} onPick={onPick} />);
  return onPick;
}

describe("importing from GitHub", () => {
  it("continues with GitHub, installs the App, then imports, each trip back to this list", async () => {
    const u = userEvent.setup();
    // Not connected: the one action is Continue with GitHub, a trip back to this list.
    api.githubMe.mockResolvedValue({ connected: false, enabled: true });
    api.githubAuthorize.mockResolvedValue({ url: "https://github.com/login/oauth/authorize?state=s1" });
    const first = render(<RepoPicker owner="ada" suggest="app" returnTo={RETURN} onPick={() => {}} />);
    await u.click(await screen.findByRole("button", { name: "Continue with GitHub" }));
    expect(api.githubAuthorize).toHaveBeenCalledWith("ada", RETURN);
    expect(leaveFor).toHaveBeenCalledWith("https://github.com/login/oauth/authorize?state=s1");
    first.unmount();

    // Connected, and the App is installed nowhere the person reaches: Install on GitHub.
    api.githubMe.mockResolvedValue({ connected: true, enabled: true, login: "ada-gh", id: 1, avatar_url: null, expires_at: null });
    api.githubRepos.mockResolvedValue({ installations: [], repos: [], install_url: null, truncated: false });
    api.githubInstall.mockResolvedValue({ url: "https://github.com/apps/roll-sh/installations/new?state=s2" });
    const second = render(<RepoPicker owner="ada" suggest="app" returnTo={RETURN} onPick={() => {}} />);
    expect(await screen.findByText(/Connected as ada-gh/)).toBeInTheDocument();
    await u.click(screen.getByRole("button", { name: "Install on GitHub" }));
    expect(api.githubInstall).toHaveBeenCalledWith("ada", RETURN);
    expect(leaveFor).toHaveBeenLastCalledWith("https://github.com/apps/roll-sh/installations/new?state=s2");
    second.unmount();

    // Back from installing: its repositories, each with Import; more is a trip away too.
    window.history.replaceState(null, "", `${RETURN}&github=installed`);
    api.githubRepos.mockResolvedValue({
      installations: [{ id: 7, account: "acme", account_type: "Organization" }],
      repos: [choice(), choice({ name: "docs", full_name: "acme/docs", can_import: false })],
      install_url: null,
      truncated: false,
    });
    const onPick = picker();
    const app = await screen.findByRole("button", { name: /acme\/app/ });
    expect(window.location.search).toBe("?add=repo");
    expect(within(app).getByText("Import")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /acme\/docs/ })).toBeDisabled();
    expect(screen.queryByRole("button", { name: "Continue with GitHub" })).toBeNull();
    await u.click(app);
    expect(onPick).toHaveBeenCalledWith({ type: "github", installation: 7, repo: expect.objectContaining({ full_name: "acme/app", readOnly: false }) });
    await u.click(screen.getByRole("button", { name: /Add repositories on GitHub/ }));
    expect(api.githubInstall).toHaveBeenLastCalledWith("ada", RETURN);
  });

  it("lists through the owner's one connection, and an owner without one is connected once by its admins", async () => {
    const u = userEvent.setup();
    const own = { configured: true, connect: true, can_manage: true, can_import: true, pending: [], waiting: [], install_url: null };
    // Not connected: its admin installs roll's App for the owner, not their own GitHub.
    api.ownerGithub.mockResolvedValue({ ...own, connections: [] });
    api.githubMe.mockResolvedValue({ connected: false, enabled: true });
    api.ownerGithubConnect.mockResolvedValue({ url: "https://github.com/login/oauth/authorize?state=b1" });
    const first = render(<RepoPicker owner="ada" suggest="app" returnTo={RETURN} onPick={() => {}} />);
    await u.click(await screen.findByRole("button", { name: "Install roll's GitHub App" }));
    expect(api.ownerGithubConnect).toHaveBeenCalledWith("ada", RETURN);
    expect(api.githubAuthorize).not.toHaveBeenCalled();
    first.unmount();

    // Connected: everyone in it picks from the connection's list, with no GitHub of their own.
    api.ownerGithub.mockResolvedValue({
      ...own,
      can_manage: false,
      connections: [{ installation_id: 7, account: "acme", account_type: "Organization", repositories: 1, suspended: false, manage_url: "https://github.com/organizations/acme/settings/installations/7", bound_by: "ada", bound_at: 1 }],
    });
    api.ownerGithubRepos.mockResolvedValue({ installations: [{ id: 7, account: "acme", account_type: "Organization" }], repos: [choice()], install_url: null, truncated: false });
    const onPick = picker();
    await u.click(await screen.findByRole("button", { name: /acme\/app/ }));
    expect(onPick).toHaveBeenCalledWith({ type: "github", installation: 7, repo: expect.objectContaining({ full_name: "acme/app" }) });
    expect(api.githubMe).toHaveBeenCalledTimes(1);
    expect(api.githubRepos).not.toHaveBeenCalled();
  });

  it("says why a trip failed and offers it again; a lapsed authorization asks to reconnect", async () => {
    const u = userEvent.setup();
    window.history.replaceState(null, "", `${RETURN}&github=error&reason=denied`);
    api.githubMe.mockResolvedValue({ connected: false, enabled: true });
    api.githubAuthorize.mockResolvedValue({ url: "https://github.com/login/oauth/authorize?state=s3" });
    const first = render(<RepoPicker owner="ada" suggest="app" returnTo={RETURN} onPick={() => {}} />);
    expect(await screen.findByRole("alert")).toHaveTextContent("declined");
    await u.click(screen.getByRole("button", { name: "Continue with GitHub" }));
    expect(leaveFor).toHaveBeenCalledWith("https://github.com/login/oauth/authorize?state=s3");
    first.unmount();

    api.githubMe.mockResolvedValue({ connected: true, enabled: true, login: "ada-gh", id: 1, avatar_url: null, expires_at: null });
    api.githubRepos.mockRejectedValue(new ApiError("expired", 409, { connected: false, reconnect: true }));
    picker();
    expect(await screen.findByText("Reconnect GitHub")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Continue with GitHub" })).toBeEnabled();
    cleanup();

    // GitHub refusing to renew it for a day: since when, and connecting again beside it.
    api.githubMe.mockResolvedValue({ connected: true, enabled: true, login: "ada-gh", id: 1, avatar_url: null, expires_at: null, refused_since: 1_766_500_000 });
    api.githubRepos.mockRejectedValue(new ApiError("roll can't reach GitHub right now", 503, null));
    picker();
    expect(await screen.findByText(/^GitHub hasn't accepted roll's sign-in since .+ Connect again if it stays like this\.$/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Continue with GitHub" })).toBeEnabled();
  });
});
