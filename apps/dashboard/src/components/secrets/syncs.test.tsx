import { act, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { Sync } from "@/lib/secrets-api";
import { SyncsView } from "./syncs";

const sync = (status: string, synced_at: number | null) =>
  ({ id: "syn_1", kind: "cloudflare-cert", environment: "staging", path: "/api", keys: ["TLS_CERT"], prefix: "", target: { zone: "0123456789abcdef0123456789abcdef", token_key: "CF_TOKEN" }, status, error: null, last_synced_at: synced_at, synced: synced_at ? 1 : 0, remote_id: synced_at ? "cf-cert-1" : null, created_at: Date.now(), created_by: "operator", paused_at: null }) as unknown as Sync;

const listSyncs = vi.fn();
// One context, as the page's is: a new api object each render would read the list on every render.
// Its folder's `can` (an admin's): the row offers Run now and Delete.
const folders = vi.fn(async () => ({ path: "/api", folders: [], can: ["read", "reveal", "write", "delete", "admin"] }));
const secrets = { api: { listSyncs, folders }, standard: [], previews: [] };
vi.mock("./secrets-page", () => ({ useSecrets: () => secrets }));

afterEach(() => vi.useRealTimers());

it("a sync just made follows its first push: the list reads again while it's pending, and stops once it isn't", async () => {
  vi.useFakeTimers();
  listSyncs.mockResolvedValueOnce({ syncs: [sync("pending", null)], kinds: [] }).mockResolvedValue({ syncs: [sync("ok", Date.now())], kinds: [] });
  render(<SyncsView />);
  await act(() => vi.advanceTimersByTimeAsync(0));
  expect(screen.getByText("never synced")).toBeTruthy();
  await act(() => vi.advanceTimersByTimeAsync(2100));
  expect(screen.getByText(/at the target/)).toBeTruthy();
  const reads = listSyncs.mock.calls.length;
  await act(() => vi.advanceTimersByTimeAsync(6000));
  expect(listSyncs.mock.calls.length).toBe(reads);
});
