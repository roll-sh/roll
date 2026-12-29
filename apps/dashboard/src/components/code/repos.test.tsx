import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import { resetOrgs, type Scope } from "@/lib/org-scope";
import type { Org } from "@/lib/orgs-api";
import { CodeRepos } from "./repos";

vi.mock("./shell", () => ({ CodeShell: ({ children }: { children: React.ReactNode }) => <>{children}</> }));
vi.mock("@/lib/workspace-store", async (orig) => ({ ...(await orig<object>()), useWorkspace: () => ({ status: "ready", projects: [], inventory: new Map(), kinds: new Set(), days: null }) }));
vi.mock("@/lib/accounts-session", async (orig) => {
  const session = { status: "signed_in", user: { id: "usr_maya", handle: "maya", admin: true } };
  return { ...(await orig<object>()), useSession: () => session };
});
vi.mock("@/lib/code-api", async (orig) => {
  const repo = (owner: string, name: string) => ({ id: name, owner, name, full_name: `${owner}/${name}`, visibility: "private", description: null, head: null, updated_at: 1, languages: [], stats: { open_changes: 0 } });
  const real = await orig<typeof import("@/lib/code-api")>();
  return { ...real, codeApi: { ...real.codeApi, info: async () => ({ stats: { merges_today: 0 } }), repos: async () => [repo("maya", "notes"), repo("acme", "shop"), repo("zoe", "diary")] } };
});

const orgs = [{ id: "org_1", name: "acme", role: "admin" } as Org];
vi.mock("@/lib/orgs-api", async (orig) => {
  const real = await orig<typeof import("@/lib/orgs-api")>();
  return { ...real, orgsApi: { ...real.orgsApi, list: async () => orgs } };
});
const at = (scope: Scope) => resetOrgs({ status: "ready", scope, orgs });
afterEach(() => {
  resetOrgs();
  vi.unstubAllGlobals();
});

test("an organisation's space lists the organisation's repositories, an admin's included", async () => {
  vi.stubGlobal("fetch", async () => Response.json([]));
  at("org_1");
  render(<CodeRepos />);
  expect(await screen.findByRole("link", { name: "shop" })).toBeTruthy();
  expect(screen.queryByRole("link", { name: "notes" })).toBeNull();
  expect(screen.queryByRole("group", { name: "Owners" })).toBeNull();
});

test("an admin's own space lists their own, and other people's only when asked", async () => {
  vi.stubGlobal("fetch", async () => Response.json([]));
  at("personal");
  render(<CodeRepos />);
  expect(await screen.findByRole("link", { name: "notes" })).toBeTruthy();
  expect(screen.queryByRole("link", { name: "diary" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "All owners" }));
  expect(screen.getByRole("link", { name: "diary" })).toBeTruthy();
});
