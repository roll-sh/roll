import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { forgetKnown } from "@/lib/known";
import { ApiError } from "@/lib/roll-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import PeoplePanel from "./panel";

const { calls, sent, fails, answers, orgs } = vi.hoisted(() => ({ orgs: [] as object[], calls: [] as string[], sent: [] as unknown[], fails: new Set<string>(), answers: {} as Record<string, unknown> }));
vi.mock("@/lib/roll-api", async (orig) => {
  const real = await orig<{ ApiError: typeof ApiError }>();
  const answer = async (path: string) => {
    const of = answers[path.split("?")[0]];
    if (of === undefined) throw new real.ApiError("not here", 404);
    return of;
  };
  return {
    ...real,
    callQuiet: answer,
    call: async (method: string, path: string, body?: unknown) => {
      if (method === "GET") return answer(path);
      calls.push(`${method} ${path}`);
      sent.push(body);
      if (fails.has(path)) throw new real.ApiError("it isn't answering", 503);
      if (path.endsWith("/invites")) return { email: "lee@example.com", url: "https://roll.example/dashboard/invites?token=rlv_x" };
    },
  };
});
vi.mock("@/lib/accounts-session", async (orig) => ({ ...(await orig<object>()), useSession: () => ({ status: "signed_in", user: { id: "usr_1", handle: "maya", admin: false } }) }));

vi.mock("@/lib/org-scope", async (orig) => ({ ...(await orig<object>()), useOrgs: () => ({ orgs, scope: "personal", status: "ready" }) }));

const KEY = "/v1/storage/buckets/invoices/keys/bk_1";
const GROUP = "/v1/workspace/projects/prj_1/groups/grp_1";
const project = { id: "prj_1", name: "shop", role: "admin", created_at: 1, resources: [{ kind: "bucket", ref: "invoices", x: 0, y: 0, added_at: 1 }] } as unknown as WorkspaceProject;
const at = (path: string) => `/v1/workspace/projects/prj_1/${path}`;
Object.assign(answers, {
  [at("members")]: [{ user: "usr_2", handle: "iris", role: "admin", environments: null }],
  [at("groups")]: [{ group: "grp_1", name: "Support", role: "admin", environments: null, members: 1 }],
  "/v1/workspace/groups": [{ id: "grp_1", name: "Support", members: 1, yours: true }],
  "/v1/workspace/groups/grp_1/members": [{ user: "usr_1", handle: "maya" }],
  "/v1/workspace/roles": { developer_default: "unprotected", products: [] },
  "/v1/storage/buckets/invoices/keys": { keys: [{ id: "bk_1", name: "month-end", last_used_at: null, by: { kind: "person", id: "usr_1" } }], others: 0 },
});

/** Takes away the group maya is in only through, with the key they made there ticked. */
async function away() {
  const close = vi.fn(), onLeft = vi.fn();
  render(<PeoplePanel project={project} first={{ current: null }} close={close} onLeft={onLeft} />);
  const row = (await screen.findByText("Support")).closest("li")!;
  await userEvent.click(within(row).getByRole("button", { name: /Admin/ }));
  await userEvent.click(within(row).getByRole("button", { name: "Remove from shop" }));
  expect(screen.getByText(/^You are in only through Support/)).toBeInTheDocument();
  await userEvent.click(await screen.findByRole("checkbox", { name: /month-end/ }));
  await userEvent.click(screen.getByRole("button", { name: "Remove and end 1 key" }));
  return { close, onLeft };
}

beforeEach(() => {
  calls.length = 0;
  sent.length = 0;
  fails.clear();
  forgetKnown();
});

/** docs/members.md: once out with their group they can end nothing here any more. */
it("ends one's own keys before taking away the group they're in through", async () => {
  const { onLeft } = await away();
  await waitFor(() => expect(onLeft).toHaveBeenCalled());
  expect(calls).toEqual([`DELETE ${KEY}`, `DELETE ${GROUP}`]);
});

it("leaves the group in when one's own key won't end", async () => {
  fails.add(KEY);
  const { onLeft } = await away();
  expect(await screen.findByRole("alert")).toHaveTextContent("You're still in: month-end couldn't be ended.");
  expect(calls).toEqual([`DELETE ${KEY}`]);
  expect(onLeft).not.toHaveBeenCalled();
});

/** Closing the panel to go and change one of them must not lose the others. */
it("keeps what somebody who's out may still know until it's done", async () => {
  Object.assign(answers, { "/v1/secrets/projects/prj_1": { environments: [{ slug: "production", protected: true, secrets: 2 }] }, "/v1/secrets/projects/prj_1/audit": [{ actor: "usr_2", action: "secrets.reveal", path: "/", keys: ["STRIPE"] }] });
  const panel = () => render(<PeoplePanel project={{ ...project, resources: [{ kind: "postgres", ref: "main", x: 0, y: 0, added_at: 1 }] }} first={{ current: null }} close={vi.fn()} onLeft={vi.fn()} />);
  const { unmount } = panel();
  const row = (await screen.findByText("iris")).closest("li")!;
  await userEvent.click(within(row).getByRole("button", { name: /Admin/ }));
  await userEvent.click(within(row).getByRole("button", { name: "Remove from shop" }));
  await screen.findByText(/^this project's secrets, at least 1 opened in the last 90 days$/);
  await userEvent.click(screen.getByRole("button", { name: "Remove" }));
  await userEvent.click(await screen.findByRole("checkbox", { name: /password/ }));
  expect(screen.getByRole("link", { name: "Secrets they opened" })).toHaveAttribute("href", expect.stringContaining("who=usr_2"));
  unmount();
  panel();
  expect(await screen.findByText("Change what iris may still know:")).toBeInTheDocument();
  expect(screen.getByRole("checkbox", { name: /password/ })).toBeChecked();
  expect(screen.getByRole("checkbox", { name: /Secrets/ })).not.toBeChecked();
  await userEvent.click(screen.getByRole("button", { name: "Done" }));
  expect(screen.queryByText(/may still know/)).not.toBeInTheDocument();
});

/** docs/members.md, "The code with an invite": nobody opens the way to Production without having read it. */
it("offers the code with an invite, unticked where a landing goes live by itself or that can't be said", async () => {
  const repo = (name: string, state: string, branches: string[] = []) => ({ ref: `maya/${name}`, production: { state, branches } });
  const was = answers["/v1/workspace/roles"];
  answers["/v1/workspace/roles"] = { developer_default: "unprotected", products: [], invite_repos: true };
  answers[at("invite-repos")] = { repos: [repo("my-shop", "asks_first", ["main"]), repo("kiosk", "straight", ["main"]), repo("loyalty", "unknown")] };
  render(<PeoplePanel project={project} first={{ current: null }} close={vi.fn()} onLeft={vi.fn()} />);
  await userEvent.type(await screen.findByRole("textbox", { name: "Invite by email" }), "lee@example.com{Enter}");
  expect(await screen.findByRole("checkbox", { name: "Can push to my-shop" })).toBeChecked();
  // The next Enter sends nothing.
  expect(screen.getByRole("button", { name: "Back" })).toHaveFocus();
  const kiosk = screen.getByRole("checkbox", { name: /^Can push to kiosk ?What lands on main goes to Production\.$/ });
  expect(kiosk).not.toBeChecked();
  expect(screen.getByRole("checkbox", { name: /^Can push to loyalty ?Couldn't check whether this goes to Production\.$/ })).not.toBeChecked();
  await userEvent.click(kiosk);
  await userEvent.click(screen.getByRole("button", { name: /^Viewer/ }));
  expect(screen.queryByRole("checkbox")).not.toBeInTheDocument();
  // What was ticked by hand is still ticked.
  await userEvent.click(screen.getByRole("button", { name: /^Admin/ }));
  await userEvent.click(screen.getByRole("button", { name: "Send invite" }));
  await waitFor(() => expect(sent).toEqual([{ email: "lee@example.com", role: "admin", environments: null, repos: [{ ref: "maya/my-shop", permission: "write" }, { ref: "maya/kiosk", permission: "write" }] }]));
  answers["/v1/workspace/roles"] = was;
  delete answers[at("invite-repos")];
});

it("tells the only owner why they can't leave, and what they can do", async () => {
  const was = answers[at("members")];
  answers[at("members")] = [{ user: "usr_1", handle: "maya", role: "owner", environments: null }, { user: "usr_2", handle: "iris", role: "admin", environments: null }];
  render(<PeoplePanel project={{ ...project, role: "owner" }} first={{ current: null }} close={vi.fn()} onLeft={vi.fn()} />);
  const row = (await screen.findByText(/^maya/)).closest("li")!;
  await userEvent.click(within(row).getByRole("button", { name: /Owner/ }));
  expect(within(row).getByText("You're the only owner, so you can't leave. Make somebody else an owner first, or delete shop in its settings.")).toBeInTheDocument();
  expect(within(row).queryByRole("button", { name: "Leave shop" })).not.toBeInTheDocument();
  answers[at("members")] = was;
});

/** docs/orgs.md, "Sharing a project": two presses, and as far from ending it. */
it("shares the project with everybody in an organisation, and whoever runs the organisation can end it", async () => {
  const was = answers[at("groups")];
  orgs.push({ id: "org_1", name: "acme", display_name: "Acme", role: "owner", members: 4, base_project_role: "none" });
  const panel = (role: string) => render(<PeoplePanel project={{ ...project, owner: "usr_1", role } as WorkspaceProject} first={{ current: null }} close={vi.fn()} onLeft={vi.fn()} />);
  const { unmount } = panel("owner");
  await userEvent.click(await screen.findByRole("button", { name: "Everybody in Acme" }));
  expect(screen.getByText(/It stays yours, and on your bill\.$/)).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: /^Owner/ })).not.toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: /^Viewer/ }));
  await userEvent.click(screen.getByRole("button", { name: "Share" }));
  await waitFor(() => expect([calls, sent]).toEqual([[`PUT ${at("orgs/org_1")}`], [{ role: "viewer", environments: null }]]));
  unmount();
  forgetKnown();

  answers[at("groups")] = [{ group: "grp_9", name: "Acme", source: "org:org_1", role: "admin", environments: null, members: 1 }];
  answers["/v1/workspace/groups/grp_9/members"] = [{ user: "usr_5", handle: "lena" }];
  panel("viewer");
  expect(await screen.findByText("Through Acme")).toBeInTheDocument();
  const row = screen.getByText("Everybody in it, 1 person").closest("li")!;
  await userEvent.click(within(row).getByRole("button", { name: /Admin/ }));
  await userEvent.click(within(row).getByRole("button", { name: "Stop sharing with Acme" }));
  expect(screen.getByText(/^lena is in only through Acme and will be out at once\./)).toBeInTheDocument();
  await userEvent.click(await screen.findByRole("button", { name: /^Stop sharing/ }));
  await waitFor(() => expect(calls.at(-1)).toBe("DELETE /v1/orgs/org_1/shared/prj_1"));
  answers[at("groups")] = was;
  orgs.length = 0;
});
