import { act, renderHook, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { resetOrgs } from "@/lib/org-scope";
import type { Org } from "@/lib/orgs-api";

vi.mock("@/lib/code-shell", () => ({
  codeShell: {
    info: async () => ({ auth: { required: true, caller: { kind: "admin", owner: null } } }),
    owners: async () => [{ name: "ada" }, { name: "bea" }],
  },
}));
vi.mock("@/lib/agents-client", () => ({ DEMO_OWNER: "demo", clientFor: (owner: string) => ({ owner }) }));
vi.mock("@/lib/agents-services", () => ({ httpServices: () => ({}) }));
const who = vi.hoisted(() => ({ handle: null as string | null }));
vi.mock("@/lib/accounts-session", () => ({ signedInHandle: async () => who.handle, useSession: () => ({ status: "loading" }) }));

const { chooseOwner, useAgentsConnection, useShownOwner } = await import("./use-connection");
const { useAgentsOwner } = await import("@/lib/on-space");
const { notifyTokenChanged } = await import("@/lib/code-token");

describe("an admin's owner", () => {
  beforeEach(() => {
    localStorage.clear();
    notifyTokenChanged();
  });

  it("is picked when roll can't tell who's signed in, never the first on the list", async () => {
    who.handle = null;
    const { result } = renderHook(() => ({ conn: useAgentsConnection({}), shown: useShownOwner() }));
    await waitFor(() => expect(result.current.conn.need).toBe("pick"));
    expect(result.current.conn.client).toBeNull();
    act(() => chooseOwner("bea"));
    await waitFor(() => expect(result.current.conn.client?.owner).toBe("bea"));
    await waitFor(() => expect(result.current.shown?.owner).toBe("bea"));
    // Kept in memory only, and gone when the credential changes.
    expect(Object.keys(localStorage).filter((k) => k.startsWith("roll:agents:owner"))).toEqual([]);
    act(() => notifyTokenChanged());
    await waitFor(() => expect(result.current.conn.need).toBe("pick"));
  });

  it("is their own for a signed-in admin, and a pick is that account's alone", async () => {
    who.handle = "bea";
    const { result, unmount } = renderHook(() => ({ conn: useAgentsConnection({}), shown: useShownOwner() }));
    await waitFor(() => expect(result.current.conn.client?.owner).toBe("bea"));
    expect(result.current.shown).toEqual({ owner: "bea", admin: true });
    act(() => chooseOwner("ada"));
    await waitFor(() => expect(result.current.conn.client?.owner).toBe("ada"));
    unmount();
    // Another admin in the same browser (no owner of their own here): they pick, never bea's pick.
    who.handle = "cyd";
    notifyTokenChanged();
    const again = renderHook(() => ({ conn: useAgentsConnection({}) }));
    await waitFor(() => expect(again.result.current.conn.need).toBe("pick"));
  });
});

/** An organisation's space shows the organisation's agents to those who run it, and the person's own to everybody else (docs/desks.md). */
describe("a space's agents", () => {
  const org = (role: "admin" | "member") => ({ status: "ready" as const, scope: "org_1" as const, orgs: [{ id: "org_1", name: "acme", role } as Org] });
  it("are its organisation's for who runs it", () => {
    vi.stubGlobal("fetch", async () => Response.json([]));
    resetOrgs(org("admin"));
    const { result } = renderHook(() => useAgentsOwner());
    expect(result.current).toEqual({ owner: "acme", wait: false });
    act(() => resetOrgs(org("member")));
    expect(result.current.owner).toBeUndefined();
    act(() => resetOrgs({ status: "ready", scope: "personal", orgs: org("admin").orgs }));
    expect(result.current.owner).toBeUndefined();
  });
});
