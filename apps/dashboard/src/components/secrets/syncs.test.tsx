import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { Sync } from "@/lib/secrets-api";
import { SyncsView } from "./syncs";

const sync = (status: string, synced_at: number | null) =>
  ({ id: "syn_1", kind: "cloudflare-cert", environment: "staging", path: "/api", keys: ["TLS_CERT"], prefix: "", target: { zone: "0123456789abcdef0123456789abcdef", token_key: "CF_TOKEN" }, status, error: null, last_synced_at: synced_at, synced: synced_at ? 1 : 0, remote_id: synced_at ? "cf-cert-1" : null, created_at: Date.now(), created_by: "operator", paused_at: null }) as unknown as Sync;

const listSyncs = vi.fn();
// One context, as the page's is: a new api object each render would read the list on every render.
// Its folder's `can` (an admin's): the row offers Run now and Delete.
const folders = vi.fn(async (_env: string, path: string) => ({ path, folders: [], can: path === "/" ? ["read", "write"] : ["read", "reveal", "write", "delete", "admin"] }));
const editSync = vi.fn();
const secrets = { api: { listSyncs, folders, editSync }, standard: [{ slug: "staging", name: "Staging" }], previews: [] };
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

it("offers Create sync only once the chosen folder is one the caller may make a sync in", async () => {
  listSyncs.mockResolvedValue({ syncs: [], kinds: [{ kind: "webhook", label: "Webhook", fields: [], values: true }] });
  render(<SyncsView />);
  const make = await screen.findByRole("button", { name: /New sync/ });
  await act(async () => void fireEvent.click(make));
  // `/`: a writer only there.
  expect(await screen.findByText(/You can't make a sync from staging/)).toBeTruthy();
  expect(screen.getByRole("button", { name: "Create sync" })).toBeDisabled();
  // `/api`: an admin there.
  await act(async () => void fireEvent.change(screen.getByDisplayValue("/"), { target: { value: "/api" } }));
  await act(async () => {});
  expect(screen.queryByText(/You can't make a sync/)).toBeNull();
  expect(screen.getByRole("button", { name: "Create sync" })).toBeEnabled();
});

it("edits a sync in place: its kind, environment and folder stay, its keys and names change", async () => {
  const hook = { ...sync("ok", Date.now()), kind: "webhook", path: "/api", keys: ["A"], prefix: "APP_", target: { url: "https://hooks.example.com/roll" } } as Sync;
  listSyncs.mockResolvedValue({ syncs: [hook], kinds: [{ kind: "webhook", label: "Webhook", fields: [{ name: "url", label: "URL", required: true, placeholder: "" }], values: true }] });
  editSync.mockResolvedValue(hook);
  render(<SyncsView />);
  await screen.findByText(/at the target/);
  await act(async () => void fireEvent.click(await screen.findByRole("button", { name: /^Edit the sync to/ })));
  expect(screen.getByDisplayValue("/api")).toHaveAttribute("readonly");
  expect(screen.getByDisplayValue("https://hooks.example.com/roll")).toBeTruthy();
  await act(async () => void fireEvent.change(screen.getByDisplayValue("A"), { target: { value: "A, B" } }));
  await act(async () => void fireEvent.change(screen.getByDisplayValue("APP_"), { target: { value: "" } }));
  await act(async () => {});
  await act(async () => void fireEvent.click(screen.getByRole("button", { name: "Save sync" })));
  expect(editSync).toHaveBeenCalledWith("syn_1", { target: { url: "https://hooks.example.com/roll" }, keys: ["A", "B"], prefix: undefined, template: undefined, keep_removed: undefined });
  expect(screen.queryByRole("button", { name: "Save sync" })).toBeNull();
});
