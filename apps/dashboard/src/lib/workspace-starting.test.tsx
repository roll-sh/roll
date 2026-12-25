import { act, renderHook } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { ResourceView } from "./workspace-resources";

const at = vi.hoisted(() => ({ state: "starting" }));
const db = (): ResourceView => ({ kind: "postgres", ref: "prj_db", name: "main", sub: "", state: at.state as ResourceView["state"], stateLabel: "", meta: "", stats: [], facts: [] });
const lists = vi.hoisted(() => vi.fn());
vi.mock("./workspace-resources", async (own) => ({
  ...(await own<typeof import("./workspace-resources")>()),
  loadInventory: async () => ({ views: new Map([["postgres:prj_db", db()]]), kinds: new Set(["postgres", "redis"]) }),
  loadKinds: lists.mockImplementation(async (kinds: Iterable<string>) => ({ read: new Set(kinds), views: [db()] })),
  spentThisMonth: async () => 0,
}));
vi.mock("./workspace-api", async (own) => ({
  ...(await own<typeof import("./workspace-api")>()),
  workspaceApi: {
    feed: async () => ({ events: [], next: null }),
    spend: () => Promise.reject(new Error()),
    projects: async () => [{ id: "prj_a", name: "shop", created_at: 1, resources: [{ kind: "postgres", ref: "prj_db", x: 0, y: 0, added_at: 1 }] }],
  },
}));
// The feed is open and says nothing.
vi.mock("./sse", () => ({ streamSse: (_: unknown, { onOpen }: { onOpen: (open: boolean) => void }) => (onOpen(true), () => {}) }));

afterEach(() => vi.useRealTimers());

it("asks again soon while something on a canvas starts, only its own product, and once a minute when it's up", async () => {
  vi.useFakeTimers();
  const { useWorkspace, workspaceState } = await import("./workspace-store");
  const { unmount } = renderHook(() => useWorkspace());
  await act(() => vi.advanceTimersByTimeAsync(100));
  const card = () => workspaceState().inventory.get("postgres:prj_db")?.state;
  expect(card()).toBe("starting");
  await act(() => vi.advanceTimersByTimeAsync(60_000));
  // Less and less often: a minute isn't thirty reads.
  expect(lists.mock.calls.length).toBeGreaterThan(3);
  expect(lists.mock.calls.length).toBeLessThan(10);
  expect(new Set(lists.mock.calls.flatMap(([kinds]) => [...kinds]))).toEqual(new Set(["postgres"]));

  at.state = "online";
  await act(() => vi.advanceTimersByTimeAsync(15_000));
  expect(card()).toBe("online");
  const asked = lists.mock.calls.length;
  await act(() => vi.advanceTimersByTimeAsync(40_000));
  expect(lists.mock.calls.length).toBe(asked);

  // It falls asleep, and no event says so.
  at.state = "idle";
  await act(() => vi.advanceTimersByTimeAsync(60_000));
  expect(card()).toBe("idle");
  expect(lists.mock.calls.length).toBe(asked + 1);
  unmount();
});
