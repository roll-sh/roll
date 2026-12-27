import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { orgsState, resetOrgs } from "@/lib/org-scope";
import type { Org, OrgInvite } from "@/lib/orgs-api";
import { Invites } from "./invites";

const { orgs, workspace, session } = vi.hoisted(() => ({
  session: { status: "signed_in" as "signed_in" | "signed_out" },
  orgs: { myInvites: vi.fn(), accept: vi.fn(), decline: vi.fn(), get: vi.fn(), list: vi.fn() },
  workspace: { myInvites: vi.fn(), accept: vi.fn(), decline: vi.fn(), peekInvite: vi.fn(async (_token: string) => ({ state: "open" })) },
}));
vi.mock("@/lib/orgs-api", async (orig) => ({ ...(await orig()), orgsApi: orgs }));
vi.mock("@/lib/workspace-api", async (orig) => ({ ...(await orig()), workspaceApi: workspace }));
vi.mock("@/lib/workspace-store", () => ({ loadWorkspace: vi.fn(async () => {}), workspaceState: () => ({ projects: [{ id: "prj_1" }] }) }));
vi.mock("@/lib/accounts-api", async (orig) => ({
  ...(await orig()),
  useSession: () => (session.status === "signed_in" ? { status: "signed_in", user: { id: "usr_linus", handle: "linus", email: "linus@example.com" } } : { status: "signed_out" }),
}));

const rollhq: Org = {
  id: "org_1",
  name: "rollhq",
  display_name: "roll HQ",
  kind: "org",
  base_repo_permission: "read",
  base_project_role: "viewer",
  created_by: "usr_ada",
  created_at: 0,
  role: "member",
  members: 3,
};
const invite: OrgInvite = { id: "oin_1", org: "org_1", org_name: "rollhq", handle: "linus", email: null, role: "member", state: "pending", created_by: "usr_ada", created_at: 0, expires_at: Date.UTC(2026, 11, 12) };

describe("an organisation invite", () => {
  beforeEach(() => {
    resetOrgs({ status: "ready" });
    for (const f of [...Object.values(orgs), workspace.myInvites, workspace.accept, workspace.decline]) f.mockReset();
    workspace.myInvites.mockResolvedValue([]);
    session.status = "signed_in";
  });

  it("accepted from its link joins the org, which becomes the app's context", async () => {
    orgs.myInvites.mockResolvedValue([invite]);
    orgs.accept.mockResolvedValue({ org: "org_1", user: "usr_linus", handle: "linus", role: "member", added_by: "usr_ada", added_at: 1 });
    orgs.get.mockResolvedValue(rollhq);
    render(<Invites orgToken="rlv_secret" />);

    // Named, and there once: not also in a list of those waiting.
    expect(await screen.findByRole("heading", { name: "rollhq" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Accept" }));
    expect(await screen.findByRole("status")).toHaveTextContent("You're in rollhq.");
    expect(orgs.accept).toHaveBeenCalledWith("rlv_secret");
    expect(screen.getByRole("link", { name: "Open rollhq" })).toHaveAttribute("href", "/dashboard");
    expect(orgsState().scope).toBe("org_1");
    // The link's token is out of the address bar as soon as it's read.
    expect(window.location.search).not.toContain("rlv_secret");
  });
});

const waiting = { id: "pin_1", project: "prj_1", project_name: "shop", email: "linus@example.com", role: "viewer", environments: null, state: "pending", created_by: "usr_ada", created_at: 0, expires_at: Date.UTC(2026, 11, 31) };

it("says what comes with the code before they accept, and never that Production is out of reach where it isn't", async () => {
  session.status = "signed_in";
  orgs.myInvites.mockResolvedValue([]);
  const code = (state: string) => ({ ...waiting, role: "developer", repos: [{ name: "ada/my-shop", permission: "write", production: { state, branches: ["main"] } }] });
  const says = async (invite: object, text: string) => {
    workspace.myInvites.mockResolvedValue([invite]);
    const { unmount } = render(<Invites token="rlv_secret" />);
    expect(await screen.findByText(text, { exact: false })).toBeInTheDocument();
    unmount();
  };
  await says(code("asks_first"), "You can build here and push to my-shop, but not change Production.");
  await says(code("straight"), "You can build here and push to my-shop. What lands on main goes to Production.");
  await says(code("unknown"), "You can build here and push to my-shop. What lands there may go to Production.");
  await says({ ...waiting, role: "developer", code_left_out: true }, "but not change Production. The code isn't part of this invite.");
});

it("isn't offered again once it's declined", async () => {
  session.status = "signed_in";
  orgs.myInvites.mockResolvedValue([]);
  workspace.myInvites.mockResolvedValueOnce([waiting]).mockResolvedValue([]);
  workspace.decline.mockResolvedValue(undefined);
  render(<Invites token="rlv_secret" />);
  fireEvent.click(await screen.findByRole("button", { name: "Decline" }));
  expect(await screen.findByText("No invites waiting.")).toBeTruthy();
  expect(workspace.decline).toHaveBeenCalledWith("rlv_secret");
  expect(screen.queryByRole("button", { name: "Accept" })).toBeNull();
});

/** A link opened signed out keeps its invite while its person signs in: sign-in comes back to
 *  this page without the token (it's out of the address bar), and an older server takes only the
 *  link for an answer. Offered once, then forgotten. */
it("keeps a link's invite through signing in", async () => {
  workspace.myInvites.mockResolvedValue([waiting]);
  orgs.myInvites.mockResolvedValue([]);
  workspace.accept.mockResolvedValue({ project: "prj_1" });
  session.status = "signed_out";
  const { unmount } = render(<Invites token="rlv_project" />);
  expect(screen.getByText(/It's here when you're back/)).toBeInTheDocument();
  unmount();

  session.status = "signed_in";
  render(<Invites />);
  expect(await screen.findByRole("heading", { name: "shop" })).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Accept" }));
  expect(await screen.findByRole("status")).toHaveTextContent("You're in.");
  expect(workspace.accept).toHaveBeenCalledWith("rlv_project");
  expect(sessionStorage.getItem("roll.invite-link")).toBeNull();
});

it("answers a project's invite from the list, and asks for its link where the server takes nothing else", async () => {
  session.status = "signed_in";
  orgs.myInvites.mockResolvedValue([]);
  const docs = { ...waiting, id: "pin_2", project: "prj_2", project_name: "docs", role: "developer", inviter: null };
  workspace.myInvites.mockResolvedValue([{ ...waiting, inviter: "maya" }, docs]);
  workspace.decline.mockReset().mockResolvedValue(undefined);
  workspace.accept.mockReset().mockResolvedValue({ project: "prj_1" });
  const { unmount } = render(<Invites />);
  expect(await screen.findByText("From maya. You can look around, and change nothing.")).toBeInTheDocument();
  expect(screen.getByText("You can build here, but not change Production.")).toBeInTheDocument();
  expect(screen.queryByText(/link/)).toBeNull();
  fireEvent.click(screen.getAllByRole("button", { name: "Decline" })[1]);
  await vi.waitFor(() => expect(workspace.decline).toHaveBeenCalledWith("pin_2"));
  await vi.waitFor(() => expect(screen.getAllByRole("button", { name: "Accept" })[0]).toBeEnabled());
  fireEvent.click(screen.getAllByRole("button", { name: "Accept" })[0]);
  expect(await screen.findByRole("status")).toHaveTextContent("You're in.");
  expect(workspace.accept).toHaveBeenCalledWith("pin_1");
  unmount();

  workspace.myInvites.mockResolvedValue([waiting]);
  render(<Invites />);
  expect(await screen.findByText("Open the link in the mail to answer")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Accept" })).toBeNull();
});

it("reads the list again when an invite in it turns out to be over", async () => {
  session.status = "signed_in";
  orgs.myInvites.mockResolvedValue([]);
  workspace.myInvites.mockResolvedValueOnce([{ ...waiting, inviter: "maya" }]).mockResolvedValue([]);
  workspace.decline.mockReset().mockRejectedValue(Object.assign(new Error("this invite was used, revoked or has expired"), { status: 404 }));
  render(<Invites />);
  fireEvent.click(await screen.findByRole("button", { name: "Decline" }));
  expect(await screen.findByText("No invites waiting.")).toBeInTheDocument();
  expect(screen.getByText(/this invite was used, revoked or has expired/)).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Decline" })).toBeNull();
});

/** A dead link while another invite waits: what the page names is what they get, or they're told the link is dead. */
it("answers the invite it names, also when the link was a dead one", async () => {
  session.status = "signed_in";
  orgs.myInvites.mockResolvedValue([]);
  workspace.myInvites.mockResolvedValue([waiting]);
  workspace.accept.mockReset().mockImplementation(async (key: string) => (key === "pin_1" ? { project: "prj_1" } : Promise.reject(Object.assign(new Error("no such invite"), { status: 404 }))));
  const { unmount } = render(<Invites token="rlv_dead" />);
  expect(await screen.findByRole("heading", { name: "shop" })).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Accept" }));
  expect(await screen.findByRole("status")).toHaveTextContent("You're in.");
  unmount();
  // An older server knows no ids.
  workspace.accept.mockRejectedValue(Object.assign(new Error("no such invite"), { status: 404 }));
  render(<Invites token="rlv_dead" />);
  fireEvent.click(await screen.findByRole("button", { name: "Accept" }));
  expect(await screen.findByText("This link has no invite for linus@example.com")).toBeInTheDocument();
});

/** Another person's link, or one that ran out: nothing to accept, and the way to the right address keeps the link. */
it("says so when a link holds no invite for who's signed in", async () => {
  session.status = "signed_in";
  workspace.myInvites.mockResolvedValue([]);
  orgs.myInvites.mockResolvedValue([]);
  render(<Invites token="rlv_other" />);
  expect(await screen.findByText("This link has no invite for linus@example.com")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Accept" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Sign in with another address" }));
  expect(sessionStorage.getItem("roll.invite-link")).toContain("rlv_other");
});

/** The inviter reads "Waiting to be let into roll" only for somebody who came with their link (docs/members.md), so sign-in has to know which it was, and never the link. */
it("hands sign-in which invite brought them, as its hash", async () => {
  session.status = "signed_out";
  const { createHash, webcrypto } = await import("node:crypto");
  // jsdom has no `subtle`.
  vi.stubGlobal("crypto", webcrypto);
  render(<Invites token="rlv_loyalty" />);
  const hash = createHash("sha256").update("rlv_loyalty").digest("hex");
  await vi.waitFor(() => expect(screen.getByRole("link", { name: "Sign in" })).toHaveAttribute("href", `/signin?return_to=${encodeURIComponent(`/dashboard/invites?came=${hash}`)}`));
  expect(screen.getByRole("link", { name: "Sign in" }).getAttribute("href")).not.toContain("rlv_");
  vi.unstubAllGlobals();
});

it("says an invite was taken back to whoever opens its link, before they sign in and after", async () => {
  workspace.peekInvite.mockResolvedValue({ state: "revoked" });
  session.status = "signed_out";
  const { unmount } = render(<Invites token="rlv_back" />);
  expect(await screen.findByRole("heading", { name: "This invite was taken back" })).toBeInTheDocument();
  unmount();
  sessionStorage.clear();
  session.status = "signed_in";
  workspace.myInvites.mockResolvedValue([]);
  orgs.myInvites.mockResolvedValue([]);
  render(<Invites token="rlv_back" />);
  expect(await screen.findByRole("heading", { name: "This invite was taken back" })).toBeInTheDocument();
});
