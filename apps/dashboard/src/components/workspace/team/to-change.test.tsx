import { act, renderHook } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import type { PlacedResource, WorkspaceProject } from "@/lib/workspace-api";

const { callQuiet } = vi.hoisted(() => ({ callQuiet: vi.fn() }));
vi.mock("@/lib/roll-api", async (real) => ({ ...(await real<object>()), callQuiet }));
beforeEach(() => localStorage.clear());

const shop = { id: "prj_1", role: "admin" } as WorkspaceProject;
const cards = ["srch_1", "srch_2"].map((ref) => ({ kind: "search", ref }) as PlacedResource);
/** The page loaded again: what's kept is only what the browser kept. */
const load = async () => {
  vi.resetModules();
  return import("./to-change");
};
const shown = ({ useOut }: Awaited<ReturnType<typeof load>>) => renderHook(() => useOut(shop.id)).result;

/** The line that says somebody was removed opens what they may still know, also in a browser that never had the list. */
it("works the list out again from when they went, and keeps its ticks over a reload", async () => {
  const went = 1_000;
  const changed: Record<string, number | null> = { srch_1: went + 1, srch_2: null };
  callQuiet.mockImplementation(async (path: string) => {
    const ref = /clusters\/(\w+)$/.exec(path)?.[1];
    if (ref) return { password_rotated_at: changed[ref] };
    if (path.endsWith("/keys")) return { keys: [] };
    // Once an admin for a while, and that's long over: what was seen then is still known.
    if (path === "/v1/access/elevations?project=prj_1&user=usr_4") return [{ user: "usr_4", role: "admin", environment: null, state: "ended", granted_at: 1, ended_at: 2 }];
    return { environments: [] };
  });
  const tom = { user: "usr_4", handle: "tom", ways: [{ role: "viewer" as const, environments: null }] };
  let page = await load();
  await page.lookBack(shop, cards, tom, went);
  let out = shown(page);
  expect(out.current.out?.left.knows).toEqual(["search:srch_1", "search:srch_2"]);
  // The one changed since is done already.
  expect([...out.current.out!.done]).toEqual(["search:srch_1"]);
  act(() => out.current.heard("search:srch_2", null));
  page = await load();
  out = shown(page);
  expect(out.current.out?.who).toEqual(["tom"]);
  // Changed while the page was closed: it says so when it's asked, and that was the last one.
  act(() => out.current.heard("search:srch_2", went + 2));
  page = await load();
  expect(shown(page).current.out).toBeUndefined();
});
