import { renderHook, waitFor } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { useDraft } from "@/lib/drafts";
import type { SearchCluster } from "@/lib/search-api";
import { appLogsHref, type DiscoverState } from "@/lib/search-discover";
import { useCame, viewIn } from "./came";

vi.mock("@/lib/search-api", async (orig) => ({ ...(await orig<object>()), searchApi: { savedSearch: vi.fn().mockRejectedValue(new Error("gone")) } }));
const c = { id: "sc_1", flavor: "elasticsearch" } as SearchCluster;

it("fills in what a link to Discover looks for and takes it out of the address", async () => {
  const href = appLogsHref({ cluster: "sc_1", stream: "logs-roll.apps-d1", service: "svc_a", environment: "production" });
  // The view is behind the #, never in what's sent to the server.
  expect(href.slice(0, href.indexOf("#"))).toBe("/dashboard/open/search/sc_1?place=discover");
  window.history.replaceState(null, "", href + "&saved=ss_gone");
  const { result } = renderHook(() => useCame(c));
  await waitFor(() => expect(result.current).toBe(true));
  expect(window.location.hash).toBe("");
  expect(window.location.search).toBe("?place=discover");
  const { result: kept } = renderHook(() => useDraft<DiscoverState | undefined>("discover:sc_1", () => undefined));
  expect(kept.current[0]).toMatchObject({ view: "logs-roll.apps-d1", range: { last: "15m" }, filters: [{ field: "roll.service_id", value: "svc_a", negate: false }, { field: "service.environment", value: "production", negate: false }] });
});

it("keeps a branch's view for the branch while only what it was made from is known", async () => {
  window.history.replaceState(null, "", appLogsHref({ cluster: "sc_5", stream: "logs-shop", service: "svc_a", environment: "production" }));
  const { result, rerender } = renderHook(({ id, meant }) => useCame({ ...c, id }, meant), { initialProps: { id: "sc_5", meant: false } });
  expect(result.current).toBe(true);
  expect(window.location.hash).not.toBe("");
  rerender({ id: "sc_6", meant: true });
  expect(result.current).toBe(false);
  await waitFor(() => expect(result.current).toBe(true));
  const draft = (id: string) => renderHook(() => useDraft<DiscoverState | undefined>("discover:" + id, () => undefined)).result.current[0];
  expect([draft("sc_5"), draft("sc_6")?.view]).toEqual([undefined, "logs-shop"]);
});

it("waits for nothing without one", () => {
  window.history.replaceState(null, "", "/dashboard/open/search/sc_1?place=discover");
  expect(renderHook(() => useCame(c)).result.current).toBe(true);
  expect(viewIn("#discover?saved=ss_1", "elasticsearch")).toBe(undefined);
});
