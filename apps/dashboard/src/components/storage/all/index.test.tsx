import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { forgetKnown } from "@/lib/known";
import { storageApi, type AccessKey, type Bucket, type StorageInfo, type StorageUsage, type StorageUsageAll } from "@/lib/storage-api";
import { accountsApi, setAccount, type StorageAccount } from "@/lib/storage-session";

const here = vi.hoisted(() => ({ admin: true, search: {} as Record<string, unknown>, go: (_: unknown) => {} }));
vi.mock("@tanstack/react-router", async (orig) => ({ ...(await orig<typeof import("@tanstack/react-router")>()), useSearch: () => here.search, useNavigate: () => (to: unknown) => here.go(to) }));
vi.mock("@/lib/accounts-session", async (orig) => ({ ...(await orig<typeof import("@/lib/accounts-session")>()), useSession: () => ({ status: "signed_in", user: { admin: here.admin } }) }));
vi.mock("@/lib/workspace-store", async (orig) => ({ ...(await orig<typeof import("@/lib/workspace-store")>()), useWorkspace: () => ({ projects: [] }) }));
vi.mock("@/components/link", () => ({ Link: (p: React.ComponentProps<"a">) => <a {...p} /> }));
vi.mock("../../app-shell", () => ({ AppShell: ({ children }: { children: React.ReactNode }) => children }));
const confirmAction = vi.hoisted(() => vi.fn<(message: string) => Promise<boolean>>());
vi.mock("@/components/confirm-dialog", () => ({ confirmAction }));
const { AllStorage } = await import(".");

const DAY = 86_400_000, GB = 1024 ** 3;
const today = new Date().toISOString().slice(0, 10);
const bucket = (name: string, gb: number, is: Partial<Bucket> = {}) =>
  ({ id: "bkt_" + name, name, public: false, folders: {}, parent: null, branches: [], bytes: gb * GB, trash_bytes: 0, version_bytes: 0, created_at: Date.now() - 200 * DAY, ...is }) as unknown as Bucket;
const used = (name: string, gb: number, usd: number) =>
  ({ bucket: name, daily: [{ day: today, class_a: 0, class_b: 0, bytes_in: 0, egress_bytes: 0, egress_cached_bytes: 0, storage_bytes: gb * GB, usd }], cost: { total_usd: usd } }) as unknown as StorageUsage;
const buckets = [bucket("assets", 30, { public: true, branches: ["assets-pr7"] }), bucket("assets-pr7", 2, { parent: { id: "bkt_assets", name: "assets", at: 0 } }), bucket("backups", 400), bucket("assets-pr7-fix", 0, { parent: { id: "bkt_assets-pr7", name: "assets-pr7", at: 0 } })];
const usage = [used("assets", 30, 16), used("assets-pr7", 2, 0.5), used("backups", 400, 7), used("old-exports", 0, 1.5)];
const all = { days: 30, daily: [{ ...usage[0].daily[0], storage_bytes: 432 * GB, usd: 25 }], buckets: usage, cost: { total_usd: 25, storage_usd: 25, class_a_usd: 0, class_b_usd: 0, egress_usd: 0, egress_cached_usd: 0, projected_month_usd: 30 } } as unknown as StorageUsageAll;
const key = (name: string, is: Partial<AccessKey>): AccessKey => ({ id: "RK" + name, name, permission: "write", buckets: null, created_at: Date.now() - 60 * DAY, last_used_at: null, ...is });
const keys = [key("old-laptop", { permission: "admin" }), key("shop", { buckets: ["assets"] }), key("fresh", { created_at: Date.now() - DAY })];

const HOUR = 3_600_000;
const info = (scrub: Partial<StorageInfo["scrub"]> = {}) =>
  ({ scrub: { last_at: Date.now() - 3 * HOUR, missing: 0, mismatched: 0, every: 7 * DAY, files: 0, more: false, ...scrub }, pricing: { usd_per_gb_month: 0.023 } }) as unknown as StorageInfo;

const asked = [vi.spyOn(storageApi, "buckets"), vi.spyOn(storageApi, "usageAll"), vi.spyOn(storageApi, "keys"), vi.spyOn(storageApi, "info")] as const;
beforeEach(() => {
  forgetKnown();
  Object.assign(here, { admin: true, search: {}, go: () => {} });
  asked.forEach((s) => s.mockReset());
  asked[0].mockResolvedValue(buckets);
  asked[1].mockResolvedValue(all);
  asked[2].mockResolvedValue(keys);
  asked[3].mockResolvedValue(info());
});
const row = async (name: string) => within((await screen.findByText(name)).closest("li")!);

it("adds a branch to its bucket and says what a deleted one cost, so the rows come to the month's spend", async () => {
  render(<AllStorage />);
  expect(await screen.findByText("2 buckets")).toBeInTheDocument();
  await waitFor(async () => expect((await row("assets")).getByText("$16.50")).toBeInTheDocument());
  expect((await row("assets")).getByText("32 GB")).toBeInTheDocument();
  expect((await row("backups")).getByText("$7.00")).toBeInTheDocument();
  expect(screen.getByText(/deleted this month cost \$1\.50 so far/)).toBeInTheDocument();
  expect(screen.getAllByText("$25.00").length).toBeGreaterThan(0);
  expect(screen.queryByText("assets-pr7")).toBeNull();
  // A branch of a branch is the same bucket's.
  expect(screen.queryByText("assets-pr7-fix")).toBeNull();
});

it("says whose buckets these are while that isn't the default account", async () => {
  vi.spyOn(accountsApi, "get").mockResolvedValue({ id: "210987654321", name: "partner", alias: null } as StorageAccount);
  render(<AllStorage />);
  await row("assets");
  expect(screen.queryByText(/storage account/)).toBeNull();
  act(() => setAccount("210987654321"));
  expect(await screen.findByText("You're in the storage account partner (210987654321)")).toBeInTheDocument();
  expect(screen.getByRole("link", { name: "Change" })).toHaveAttribute("href", "/dashboard/storage/-/accounts");
  act(() => setAccount(null));
  expect(screen.queryByText(/storage account/)).toBeNull();
});

it("shows only the buckets anyone can open files of, when that's asked for", async () => {
  here.search = { open: 1 };
  render(<AllStorage />);
  await row("assets");
  expect(screen.queryByText("backups")).toBeNull();
});

it("says which key nobody has used, and deletes it only after asking", async () => {
  here.search = { key: "RKold-laptop" };
  const drop = vi.spyOn(storageApi, "deleteKey").mockResolvedValue({ deleted: "RKold-laptop" });
  render(<AllStorage />);
  const panel = await screen.findByRole("complementary", { name: "Key old-laptop" });
  expect(within(panel).getByText(/^Never used, and made/)).toBeInTheDocument();
  expect(screen.queryByText("shop")).toBeNull();
  confirmAction.mockResolvedValueOnce(false).mockResolvedValueOnce(true);
  fireEvent.click(within(panel).getByRole("button", { name: "Delete key" }));
  await waitFor(() => expect(confirmAction).toHaveBeenCalledOnce());
  expect(drop).not.toHaveBeenCalled();
  fireEvent.click(within(panel).getByRole("button", { name: "Delete key" }));
  await waitFor(() => expect(screen.queryByText("old-laptop")).toBeNull());
  expect(drop).toHaveBeenCalledWith("RKold-laptop");
});

it("makes a key that only reads the buckets that were picked, and shows its secret this once", async () => {
  here.search = { key: "new" };
  here.go = (to) => (here.search = (to as { search: Record<string, unknown> }).search);
  const secret = "sample-secret";
  const make = vi.spyOn(storageApi, "createKey").mockImplementation(async (name, permission, buckets) => ({ ...key(name, { permission, buckets }), created_at: Date.now(), secret_access_key: secret }));
  const page = render(<AllStorage />);
  const aside = await screen.findByRole("complementary", { name: "New key" });
  const panel = within(aside);
  // Escape leaves the field first, and only the next one closes.
  fireEvent.keyDown(panel.getByRole("textbox", { name: "The key's name" }), { key: "Escape" });
  expect(aside).toHaveFocus();
  expect(here.search.key).toBe("new");
  fireEvent.change(panel.getByRole("textbox", { name: "The key's name" }), { target: { value: "deploy-bot" } });
  expect(panel.getByRole("button", { name: "Make key" })).toBeDisabled();
  for (const name of ["assets", "backups"]) fireEvent.click(panel.getByRole("checkbox", { name }));
  fireEvent.click(panel.getByRole("button", { name: "Make key" }));
  await waitFor(() => expect(make).toHaveBeenCalledWith("deploy-bot", "read", ["assets", "backups"]));
  await waitFor(() => expect(here.search.key).toBe("RKdeploy-bot"));
  page.rerender(<AllStorage />);
  expect(await screen.findByText(new RegExp(secret))).toBeInTheDocument();
  // One Escape says so first: nobody can see it again, and a key for one bucket isn't in this list either.
  expect(screen.getByRole("button", { name: /^Copy/ })).toHaveFocus();
  fireEvent.keyDown(document.body, { key: "Escape" });
  expect(here.search.key).toBe("RKdeploy-bot");
  expect((await row("assets, backups")).getByText("deploy-bot")).toBeInTheDocument();
  // Coming back to the page, the key is there and its secret isn't.
  page.unmount();
  render(<AllStorage />);
  expect(await screen.findByRole("complementary", { name: "Key deploy-bot" })).toBeInTheDocument();
  expect(screen.queryByText(new RegExp(secret))).toBeNull();
});

it("says which bucket has missing or damaged files, and nothing of the kind while all are there", async () => {
  const page = render(<AllStorage />);
  expect(await screen.findByText("All files checked 3h ago")).toBeInTheDocument();
  expect(screen.queryByRole("alert")).toBeNull();
  page.unmount();
  forgetKnown();
  asked[0].mockResolvedValue([buckets[0], buckets[1], { ...buckets[2], damaged: 2 }]);
  asked[3].mockResolvedValue(info({ missing: 1, mismatched: 1, files: 2 }));
  here.go = (to) => (here.search = (to as { search: Record<string, unknown> }).search);
  const list = vi.spyOn(storageApi, "damaged").mockResolvedValue({ files: [{ key: "db/2026-12-01.dump", size: 5, modified_at: 0, is: "missing", where: "now", version_id: null, deleted_at: null }], hidden: { objects: 1, prefixes: 0 }, more: false });
  const again = render(<AllStorage />);
  const alert = await screen.findByRole("alert");
  expect(alert).toHaveTextContent("2 files are missing or damaged in backups");
  expect(screen.queryByText(/^All files checked/)).toBeNull();
  // No file is named before somebody asks for the list.
  expect(list).not.toHaveBeenCalled();
  fireEvent.click(within(alert).getByRole("button", { name: "backups" }));
  again.rerender(<AllStorage />);
  expect(await screen.findByText("db/2026-12-01.dump")).toBeInTheDocument();
  expect(screen.getByText(/1 private file you can't see the name of/)).toBeInTheDocument();
});

it("says when the check is late, without calling any file damaged", async () => {
  asked[3].mockResolvedValue(info({ last_at: Date.now() - 23 * DAY }));
  render(<AllStorage />);
  expect(await screen.findByText(/^Files were last checked .* That should happen every week\.$/)).toBeInTheDocument();
  expect(screen.queryByRole("alert")).toBeNull();
});

it("asks nothing for somebody who doesn't run this roll", async () => {
  here.admin = false;
  render(<AllStorage />);
  expect(await screen.findByText(/Only roll's admins use this page/)).toBeInTheDocument();
  for (const s of asked) expect(s).not.toHaveBeenCalled();
});
