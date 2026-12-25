import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactNode } from "react";
import { afterEach, expect, it, vi } from "vitest";
import type { DeletedSearchCluster, SearchCluster, SearchInfo } from "@/lib/search-api";
import { MarkStateProvider } from "@/components/mark-state";
import { SearchClusters } from "./clusters";

const api = vi.hoisted(() => ({ info: vi.fn(), list: vi.fn(), deleted: vi.fn(), usageAll: vi.fn(), create: vi.fn(), restore: vi.fn(), unload: vi.fn() }));
vi.mock("@/lib/search-api", async (orig) => ({ ...(await orig<typeof import("@/lib/search-api")>()), searchApi: api }));
vi.mock("../app-shell", () => ({
  AppShell: ({ actions, children }: { actions?: ReactNode; children: ReactNode }) => (
    <div>
      {actions}
      <main>{children}</main>
    </div>
  ),
}));

const PASSWORD = "pw-only-once-7f3a9c";

const info = {
  version: "9.5.5",
  opensearch_version: "3.9.0",
  region: "eu-central-1",
  http: "127.0.0.1:9200",
  tls: false,
  defaults: { flavor: "elasticsearch", idle_timeout_s: 900, max_in_flight: 64, max_body_mb: 100, destructive_requires_name: true, protected: false },
  pricing: { usd_per_gib_hour: 0.01, usd_per_vcpu_hour: 0.04, usd_per_gb_month_s3: 0.023 },
  backup_days: 7,
  deleted_retention_s: 7 * 86_400,
} as unknown as SearchInfo;

function cluster(name: string, extra: Partial<SearchCluster> = {}): SearchCluster {
  return {
    id: `sc_${name}`,
    name,
    flavor: "elasticsearch",
    url: `http://${name}.search.test`,
    username: name,
    status: { state: "asleep" },
    indices: 0,
    docs: 0,
    stored_bytes: 0,
    kept_bytes: 0,
    branches: [],
    idle_timeout_s: 900,
    ...extra,
  } as unknown as SearchCluster;
}

afterEach(() => vi.clearAllMocks());

const page = () => (
  <MarkStateProvider>
    <SearchClusters />
  </MarkStateProvider>
);

function serve(clusters: SearchCluster[], deleted: DeletedSearchCluster[] = []) {
  api.info.mockResolvedValue(info);
  api.list.mockImplementation(async () => [...clusters]);
  api.deleted.mockImplementation(async () => [...deleted]);
  api.usageAll.mockResolvedValue({ clusters: [] });
}

it("creates a cluster and shows its password once: gone once saved, and not there after a reload", async () => {
  const user = userEvent.setup();
  const live: SearchCluster[] = [];
  serve(live);
  api.create.mockImplementation(async (name: string) => {
    live.push(cluster(name));
    // Only the create's answer carries the password; the list never does.
    return cluster(name, { password: PASSWORD } as Partial<SearchCluster>);
  });
  const { unmount } = render(page());

  await user.click(await screen.findByRole("button", { name: "New cluster" }));
  await user.type(screen.getByRole("textbox", { name: "Cluster name" }), "Logs");
  await user.click(screen.getByRole("checkbox", { name: /Daily backups/ }));
  await user.click(screen.getByRole("button", { name: "Create" }));
  expect(api.create).toHaveBeenCalledWith("logs", expect.objectContaining({ flavor: "elasticsearch", backups: false }));

  // Masked until revealed, and only on this one panel.
  const once = (await screen.findByText(/logs is ready/)).closest("section, div[class*=rise]") as HTMLElement;
  expect(once).toHaveTextContent("shown once");
  expect(screen.queryByText(PASSWORD)).not.toBeInTheDocument();
  await user.click(within(once).getAllByRole("button", { name: "Reveal" })[0]);
  expect(screen.getByText(PASSWORD)).toBeInTheDocument();

  await user.click(screen.getByRole("button", { name: "I've saved it" }));
  expect(screen.queryByText(/logs is ready/)).not.toBeInTheDocument();
  expect(document.body).not.toHaveTextContent(PASSWORD);

  unmount();
  render(page());
  expect(await screen.findByText("logs")).toBeInTheDocument();
  expect(screen.queryByText(/is ready/)).not.toBeInTheDocument();
  expect(document.body).not.toHaveTextContent(PASSWORD);
  for (const store of [localStorage, sessionStorage])
    for (let i = 0; i < store.length; i++) expect(store.getItem(store.key(i) ?? "")).not.toContain(PASSWORD);
});

it("says for a week why a cluster somebody deleted is in the list again", async () => {
  const now = Math.floor(Date.now() / 1000);
  serve([
    cluster("shop", { delete_stopped: { began_at: 1_798_027_200, shown_at: now - 3600 } }),
    cluster("blog", { delete_stopped: { began_at: null, shown_at: now - 8 * 86_400 } }),
  ]);
  render(page());
  expect(await screen.findByText(/is here again: its deletion didn't finish on Dec 23\. Delete it again if you don't need it\./)).toHaveTextContent(/^shop/);
  expect(screen.getAllByText(/is here again/)).toHaveLength(1);
});

it("restores a deleted cluster, asking for a new name when another cluster took its own", async () => {
  const user = userEvent.setup();
  const gone = { ...cluster("logs"), id: "sc_old", deleted_at: Math.floor(Date.now() / 1000) - 3600, purge_at: Math.floor(Date.now() / 1000) + 6 * 86_400 } as unknown as DeletedSearchCluster;
  const live = [cluster("logs")];
  const deleted = [gone];
  serve(live, deleted);
  api.restore.mockImplementation(async (id: string, name?: string) => {
    if (!name) throw new Error("the name logs is taken by another search cluster: restore under another name with {\"name\": \"…\"}");
    deleted.length = 0;
    live.push(cluster(name, { id }));
    return live.at(-1);
  });
  render(page());

  const section = (await screen.findByRole("heading", { name: "Recently deleted" })).closest("section") as HTMLElement;
  await user.click(within(section).getByRole("button", { name: "Restore" }));
  expect(api.restore).toHaveBeenCalledWith("sc_old", undefined);
  expect(await within(section).findByText(/the name logs is taken by another search cluster/)).toBeInTheDocument();

  const rename = within(section).getByRole("textbox");
  expect(rename).toHaveValue("logs-restored");
  await user.click(within(section).getByRole("button", { name: "Restore" }));
  expect(api.restore).toHaveBeenLastCalledWith("sc_old", "logs-restored");
  await waitFor(() => expect(screen.queryByRole("heading", { name: "Recently deleted" })).not.toBeInTheDocument());
  expect(screen.getByText("logs-restored")).toBeInTheDocument();
});
