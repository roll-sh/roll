import type { ReactNode } from "react";
import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ApiError, type HostConnection, type HostInfo, type HostRepo, type Remote } from "@/lib/code-api";
import { realise, type RepoPick } from "@/lib/project-repos";
import type { WorkspaceState } from "@/lib/workspace-store";
import { api, resetApi } from "@/test/api";
import { repo, T0 } from "@/test/fixtures";
import { RepoPicker } from "../workspace/repo-picker";
import { HostConnections } from "./host-connections";
import { RemoteSheet } from "./remote-panel";

vi.mock("@/lib/code-api", async (orig) => ({ ...(await orig<typeof import("@/lib/code-api")>()), ...(await import("@/test/api")).apiModule }));
const place = vi.fn();
vi.mock("@/lib/workspace-store", async (orig) => ({
  ...(await orig<typeof import("@/lib/workspace-store")>()),
  useWorkspace: () => ({ projects: [] }) as unknown as WorkspaceState,
  workspace: { place: (...a: unknown[]) => place(...a), refreshViews: () => {} },
}));
vi.mock("@tanstack/react-router", async (orig) => ({ ...(await orig<typeof import("@tanstack/react-router")>()), useNavigate: () => vi.fn() }));
vi.mock("@/components/link", () => ({ Link: ({ href, children, className }: { href: string; children: ReactNode; className?: string }) => <a href={href} className={className}>{children}</a> }));

/**
 * Connecting a repository from a host other than GitHub's App (docs/code/hosts.md): a connection
 * made with a token, its repositories, a plain git remote, and a connected repository's Remote
 * panel when the link is paused or gone.
 */

const features = { issues: true, changes: true, hooks: true, statuses: true, listing: true };
const host = (kind: HostInfo["kind"], over: Partial<HostInfo> = {}): HostInfo => ({
  kind,
  name: kind,
  available: true,
  connect: kind === "github" ? "app" : kind === "git" ? "remote" : "token",
  default_base_url: null,
  needs_base_url: false,
  needs_workspace: false,
  features,
  ...over,
});
const connection = (over: Partial<HostConnection> = {}): HostConnection => ({
  id: "hc_1",
  kind: "gitlab",
  base_url: "https://gitlab.com",
  scheme: "access",
  username: null,
  workspace: null,
  label: null,
  created_by: "acme",
  created_at: T0,
  account: null,
  account_note: null,
  product: null,
  repos: [],
  ...over,
});
const hostRepo = (over: Partial<HostRepo> = {}): HostRepo => ({
  path: "acme/api",
  id: "42",
  description: "The API",
  private: true,
  archived: false,
  default_branch: "main",
  web_url: "https://gitlab.com/acme/api",
  can_push: true,
  connected_repo: null,
  ...over,
});
const remote = (over: Partial<Remote> = {}): Remote => ({
  kind: "gitlab",
  connection: "hc_1",
  base_url: "https://gitlab.com",
  path: "acme/api",
  id: "42",
  web_url: "https://gitlab.com/acme/api",
  clone_url: "https://gitlab.com/acme/api.git",
  mirror: { state: "ok", last_push_at: T0, behind: 0, error: null },
  remote_head: null,
  connected: true,
  private: true,
  default_branch_protected: true,
  hook_id: "7",
  catching_up: null,
  ...over,
});

const TOKEN = "glpat-SECRET_TOKEN_0123456789";

beforeEach(() => {
  resetApi();
  vi.useFakeTimers({ shouldAdvanceTime: true });
  api.repos.mockResolvedValue([]);
  api.github.mockResolvedValue({ configured: false, app_slug: null, install_url: null, user_auth: false });
  api.hosts.mockResolvedValue({ hosts: (["github", "gitlab", "bitbucket", "bitbucket-dc", "gitea", "azure", "git"] as const).map((k) => host(k)) });
  api.hostConnections.mockResolvedValue({ connections: [] });
});
afterEach(() => vi.useRealTimers());

const user = () => userEvent.setup({ delay: null, advanceTimers: vi.advanceTimersByTime });

function picker() {
  const onPick = vi.fn<(p: RepoPick) => void>();
  render(<RepoPicker owner="acme" suggest="app" returnTo="/dashboard" onPick={onPick} />);
  return onPick;
}

describe("connecting a repository from another host", () => {
  it("connects GitLab with a token, then picks one of its repositories", async () => {
    const u = user();
    const onPick = picker();
    api.createHostConnection.mockResolvedValue(connection());
    api.hostRepos.mockResolvedValue({ repos: [hostRepo(), hostRepo({ path: "acme/web", id: "43", connected_repo: "acme/web" })], next: null });

    await u.click(await screen.findByRole("button", { name: /^Connect a repository/ }));
    await u.click(await screen.findByRole("button", { name: /^GitLab/ }));
    const token = screen.getByLabelText("Access token");
    expect(token).toHaveAttribute("type", "password");
    await u.type(token, TOKEN);
    await u.click(screen.getByRole("button", { name: "Connect GitLab" }));

    // gitlab.com is the default: no base URL is sent, only what the host takes.
    expect(api.createHostConnection).toHaveBeenCalledWith("acme", { kind: "gitlab", token: TOKEN, scheme: "access" });
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(await screen.findByText("Connected as acme/web")).toBeInTheDocument();
    expect(document.body.outerHTML).not.toContain(TOKEN);

    await u.click(screen.getByRole("button", { name: /acme\/api/ }));
    expect(onPick).toHaveBeenCalledWith({ type: "host", owner: "acme", connection: connection({ repos: [] }), repo: hostRepo() });
  });

  it("shows the API's words when the host refuses the token, and stays on the form", async () => {
    const u = user();
    picker();
    api.createHostConnection.mockRejectedValue(new ApiError("GitLab refused the token", 422, { error: "GitLab refused the token" }));

    await u.click(await screen.findByRole("button", { name: /^Connect a repository/ }));
    await u.click(await screen.findByRole("button", { name: /^GitLab/ }));
    await u.type(screen.getByLabelText("Access token"), TOKEN);
    await u.click(screen.getByRole("button", { name: "Connect GitLab" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("GitLab refused the token");
    expect(screen.getByRole("button", { name: "Connect GitLab" })).toBeEnabled();
    expect(api.hostRepos).not.toHaveBeenCalled();
  });

  it("takes any git remote by URL, says what it can't do, and sends its login with the new repository", async () => {
    const u = user();
    const onPick = picker();
    await u.click(await screen.findByRole("button", { name: /^Connect a repository/ }));
    await u.click(await screen.findByRole("button", { name: /^Any git remote/ }));
    expect(screen.getByText(/bring merge requests or issues/)).toBeInTheDocument();

    await u.type(screen.getByLabelText("Remote URL"), "http://git.example.com/acme/tool.git");
    expect(screen.getByText("roll fetches over HTTPS only.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Continue" })).toBeDisabled();
    await u.clear(screen.getByLabelText("Remote URL"));
    await u.type(screen.getByLabelText("Remote URL"), "https://git.example.com/acme/tool.git");
    await u.type(screen.getByLabelText("Username (optional)"), "bot");
    await u.type(screen.getByLabelText("Token or password (optional)"), "s3cret");
    await u.click(screen.getByRole("button", { name: "Continue" }));

    const pick = onPick.mock.calls[0][0];
    expect(pick).toEqual({ type: "git", url: "https://git.example.com/acme/tool.git", username: "bot", token: "s3cret" });
    api.createRepo.mockResolvedValue(repo({ name: "tool", source: "git" }));
    await realise(pick, "acme");
    expect(api.createRepo).toHaveBeenCalledWith(
      expect.objectContaining({ owner: "acme", name: "tool", source: { git: { url: "https://git.example.com/acme/tool.git", username: "bot", token: "s3cret" } } }),
    );
  });
});

describe("an owner's connected hosts", () => {
  it("brings a repository in from a connection that has none yet, under that owner and on no project", async () => {
    const u = user();
    const onMade = vi.fn();
    const forgejo = connection({ id: "hc_9", kind: "gitea", base_url: "https://git.example.com", scheme: null, product: "forgejo" });
    api.hostConnections.mockResolvedValue({ connections: [forgejo] });
    api.hostRepos.mockResolvedValue({ repos: [hostRepo({ path: "acme/site", id: "7" }), hostRepo({ path: "acme/web", id: "8", connected_repo: "acme/web" })], next: null });
    api.repo.mockRejectedValue(new ApiError("not found", 404, { error: "not found" }));
    const made = repo({ name: "site", source: "gitea" });
    api.createRepo.mockResolvedValue(made);
    render(<HostConnections owner="acme" onMade={onMade} />);

    expect(await screen.findByText("No repository yet.")).toBeInTheDocument();
    // roll learned which product the server is: named as it is, not "Gitea or Forgejo".
    expect(screen.getAllByText("Forgejo").length).toBeGreaterThan(0);
    await u.click(screen.getByRole("button", { name: /Bring in a repository/ }));
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(await screen.findByText("Connected as acme/web")).toBeInTheDocument();
    await u.click(screen.getByRole("button", { name: /acme\/site/ }));

    await u.click(await screen.findByRole("button", { name: "Public" }));
    await act(() => vi.advanceTimersByTimeAsync(600));
    await waitFor(() => expect(screen.getByRole("button", { name: "Connect and import" })).toBeEnabled());
    await u.click(screen.getByRole("button", { name: "Connect and import" }));

    await waitFor(() => expect(onMade).toHaveBeenCalledWith(made));
    expect(api.createRepo).toHaveBeenCalledWith({ owner: "acme", name: "site", visibility: "public", source: { host: { connection: "hc_9", path: "acme/site" } } });
    expect(place).not.toHaveBeenCalled();
  });
});

describe("a connection whose token the host refused", () => {
  it("says so in its row and replaces the token in place, keeping its repositories", async () => {
    const u = user();
    const refused = connection({ account: "roll-bot", refused_at: T0, repos: ["acme/api"] });
    api.hostConnections.mockResolvedValueOnce({ connections: [refused] }).mockResolvedValue({ connections: [{ ...refused, refused_at: null, replaced_at: T0 }] });
    api.replaceHostToken.mockResolvedValue({ ...refused, refused_at: null, replaced_at: T0 });
    render(<HostConnections owner="acme" />);

    expect(await screen.findByText(/refused this token/)).toBeInTheDocument();
    await u.click(screen.getByRole("button", { name: "Replace token" }));
    expect(screen.getByText(/It must act as roll-bot/)).toBeInTheDocument();
    await u.type(screen.getByLabelText("New access token"), TOKEN);
    await u.click(screen.getByRole("button", { name: "Replace token" }));

    expect(api.replaceHostToken).toHaveBeenCalledWith("acme", "hc_1", { token: TOKEN });
    await waitFor(() => expect(screen.queryByText(/refused this token/)).not.toBeInTheDocument());
    expect(api.deleteHostConnection).not.toHaveBeenCalled();
    expect(document.body.outerHTML).not.toContain(TOKEN);
  });
});

describe("the Remote panel", () => {
  it("says why pushes are paused, in the API's words, and looks at the host again on request", async () => {
    const u = user();
    const onChanged = vi.fn();
    const why = "GitLab and roll both changed src/app.ts, src/db.ts; merge on one side";
    const back = repo({ source: "gitlab", remote: remote({ mirror: { state: "pending", last_push_at: T0, behind: 3, error: null } }) });
    api.reconnectRepo.mockResolvedValue(back);
    render(<RemoteSheet repo={repo({ source: "gitlab", remote: remote({ mirror: { state: "paused", last_push_at: T0, behind: 3, error: why } }) })} manage onChanged={onChanged} />);
    const banner = screen.getByText("Pushes to GitLab are paused").closest("[role=status]") as HTMLElement;
    expect(within(banner).getByText(why)).toBeInTheDocument();
    expect(screen.getByText("3 to push")).toBeInTheDocument();
    await u.click(within(banner).getByRole("button", { name: /Check again/ }));
    await waitFor(() => expect(onChanged).toHaveBeenCalledWith(back));
    expect(api.reconnectRepo).toHaveBeenCalledWith("acme/web", {});
  });

  it("reconnects a disconnected repository through another of the owner's connections", async () => {
    const u = user();
    const onChanged = vi.fn();
    const gone = remote({ connected: false, connection: "hc_1", mirror: { state: "paused", last_push_at: T0, behind: 0, error: "the host connection was removed" } });
    // The old connection was removed; another GitLab one and a Bitbucket one remain.
    api.hostConnections.mockResolvedValue({ connections: [connection({ id: "hc_2", label: "gitlab bot" }), connection({ id: "hc_3", kind: "bitbucket", base_url: "https://bitbucket.org", workspace: "acme" })] });
    const back = repo({ source: "gitlab", remote: remote({ connection: "hc_2" }) });
    api.reconnectRepo.mockResolvedValue(back);
    render(<RemoteSheet repo={repo({ source: "gitlab", remote: gone })} manage onChanged={onChanged} />);

    expect(screen.getByText("Disconnected from GitLab")).toBeInTheDocument();
    expect(screen.getByText(/The host connection was removed/)).toBeInTheDocument();
    await u.click(screen.getByRole("button", { name: /Reconnect/ }));
    const through = await screen.findByLabelText("Through");
    expect(within(through).getAllByRole("option").map((o) => o.textContent)).toEqual(["gitlab bot", "A new connection…"]);
    await u.click(screen.getByRole("button", { name: "Reconnect" }));

    await waitFor(() => expect(onChanged).toHaveBeenCalledWith(back));
    expect(api.reconnectRepo).toHaveBeenCalledWith("acme/web", { connection: "hc_2" });
  });
});
