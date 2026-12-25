import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { forgetKnown } from "@/lib/known";
import { ApiError } from "@/lib/roll-api";
import type { WorkspaceProject } from "@/lib/workspace-api";
import PeoplePanel from "./panel";
import { exceptions } from "./words";

const { calls, answers } = vi.hoisted(() => ({ calls: [] as string[], answers: {} as Record<string, unknown> }));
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
      calls.push(`${method} ${path} ${JSON.stringify(body)}`);
      return path.endsWith("/invites") ? { email: "jonas@acme.com", url: "https://roll.sh/i" } : {};
    },
  };
});
const link = (field: string) => ({ kind: "redis", ref: "rdb_1", field, mode: "live", options: {} });
vi.mock("@/lib/secrets-api", async (orig) => ({
  ...(await orig<object>()),
  secretsApi: () => ({
    environments: async () => [],
  }),
}));
vi.mock("@/lib/accounts-session", async (orig) => ({ ...(await orig<object>()), useSession: () => ({ status: "signed_in", user: { id: "usr_1", handle: "maya", admin: false } }) }));

const project = { id: "prj_1", name: "shop", role: "admin", created_at: 1, resources: [{ kind: "redis", ref: "rdb_1", home: "here", x: 0, y: 0, added_at: 1 }] } as unknown as WorkspaceProject;
const at = (path: string) => `/v1/workspace/projects/prj_1/${path}`;
const person = (user: string, handle: string, unprotected: boolean) => ({ kind: "person", id: user, user, handle, name: handle, outcome: "allow", rule: { product: "redis", unprotected } });
Object.assign(answers, {
  [at("members")]: [{ user: "usr_1", handle: "maya", role: "admin", environments: null }, { user: "usr_3", handle: "lee", role: "developer", environments: null }],
  [at("groups")]: [],
  "/v1/secrets/projects/prj_1/grid": {
    truncated: false,
    grids: [
      { path: "/", rows: [{ key: "CACHE_URL", cells: { staging: { source: "own", updated_by: "usr_3", link: link("url") }, production: { source: "own", updated_by: "usr_2", link: link("url") } } }, { key: "CACHE_HOST", cells: { staging: { source: "own", updated_by: "usr_3", link: link("host") } } }] },
      { path: "/services/svc_1", rows: [{ key: "REDIS_URL", cells: { staging: { source: "own", updated_by: "usr_3", link: link("url") } } }] },
    ],
  },
  "/v1/workspace/roles": { developer_default: "unprotected", products: [] },
  "/v1/access/reach": { seen: "project", lines: [person("usr_1", "maya", false), person("usr_3", "lee", true), { kind: "token", id: "tok_1", user: "usr_3", name: "a token", outcome: "allow", private: true }] },
  "/v1/redis/databases": [{ id: "rdb_1", name: "cache", protected: false, parent_id: null }, { id: "rdb_2", name: "try", protected: false, parent_id: "rdb_1" }],
});

beforeEach(() => {
  calls.length = 0;
  answers[at("can")] = { project: { can: [], ask: [] }, resources: { "redis:rdb_1": { protected: false, can: ["admin"], ask: [] } }, next: null };
  forgetKnown();
});
async function invite() {
  render(<PeoplePanel project={project} first={{ current: null }} close={vi.fn()} onLeft={vi.fn()} />);
  await userEvent.type(await screen.findByRole("textbox", { name: "Invite by email" }), "jonas@acme.com{Enter}");
}

/** docs/members.md: a developer opens a database until it's protected, and a link reads at the rights of whoever made it. */
it("protects a database before somebody is let in, says what that costs, and takes it back", async () => {
  await invite();
  await userEvent.click(await screen.findByRole("button", { name: /^Protect / }));
  const asked = screen.getByRole("group", { name: /^Protect / });
  await waitFor(() => expect(asked).toHaveTextContent("lee can't change it or get its password any more, and neither can 1 of their keys. A password they know works until you make a new one."));
  // An admin's own link, an address and what an app linked itself go on.
  expect(asked).toHaveTextContent("CACHE_URL in Staging stops filling in, so the next deploy fails.");
  expect(screen.getByRole("link", { name: "CACHE_URL" })).toHaveAttribute("href", "/dashboard/projects/prj_1?card=secrets&item=/CACHE_URL");
  expect(asked).not.toHaveTextContent("CACHE_HOST");
  expect(asked).not.toHaveTextContent("REDIS_URL");
  expect(screen.queryByRole("button", { name: "Send invite" })).not.toBeInTheDocument();
  await userEvent.click(screen.getByRole("checkbox", { name: /^Protect try too/ }));
  await userEvent.click(screen.getByRole("button", { name: "Protect" }));
  await userEvent.click(await screen.findByRole("button", { name: "Undo" }));
  await screen.findByRole("button", { name: /^Protect / });
  const mark = (id: string, to: boolean) => `PATCH /v1/redis/databases/${id} {"protected":${to}}`;
  expect(calls).toEqual([mark("rdb_1", true), mark("rdb_2", true), mark("rdb_1", false), mark("rdb_2", false)]);
});

it("names who can protect it to somebody who can't", async () => {
  answers[at("can")] = { project: { can: [], ask: [] }, resources: { "redis:rdb_1": { protected: false, can: ["read"], ask: [] } }, next: null };
  await invite();
  expect(await screen.findByText("maya or lee can protect it")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: /^Protect / })).not.toBeInTheDocument();
});

/** The same as roll-auth's `roles::rules`. */
it("says what's open to a developer as rolld decides it", () => {
  const cards = [{ kind: "redis", ref: "r", members: true, name: "cache" }, { kind: "search", ref: "s", members: true, name: "catalog" }, { kind: "stream", ref: "q", members: false, name: "events" }] as const;
  const of = (environments: string[] | null) => exceptions({ role: "developer", environments }, cards, "unprotected");
  expect(of(null).marked.map((c) => c.name)).toEqual(["cache", "catalog"]);
  expect(of(null).says).toEqual(["events: people you invite can't open it yet"]);
  // One the server says nothing of isn't said to be shut, also beside others it does.
  const untold = exceptions({ role: "developer", environments: null }, [cards[0], { kind: "redis", ref: "u", name: "carts" }], "unprotected");
  expect(untold.says).toEqual([]);
  expect(untold.marked.map((c) => c.name)).toEqual(["cache", "carts"]);
  // Nor while it's being made: it has no home yet.
  expect(exceptions({ role: "developer", environments: null }, [{ ...cards[2], provisioning: { state: "provisioning" } as never }], "unprotected").says).toEqual([]);
  // A cluster has no environments, so a role that names some doesn't open it.
  expect(of(["staging"]).marked.map((c) => c.name)).toEqual(["cache"]);
  expect(of(["staging"]).says[0]).toBe("catalog: they can look, not change");
});
