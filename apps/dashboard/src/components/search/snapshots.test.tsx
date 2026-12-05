import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import type { SearchCluster } from "@/lib/search-api";
import { SnapshotsTab } from "./snapshots";

const api = vi.hoisted(() => ({ indices: vi.fn() }));
const esJson = vi.hoisted(() => vi.fn());
vi.mock("@/lib/search-api", async (orig) => ({ ...(await orig<typeof import("@/lib/search-api")>()), searchApi: api, esJson }));

const cluster = { id: "c1", name: "shop", flavor: "elasticsearch" } as unknown as SearchCluster;

it("restores a snapshot: refused over an open index, then under new names, followed until every index is back", async () => {
  const user = userEvent.setup();
  api.indices.mockResolvedValue([{ index: "products", status: "open" }]);
  const restores: { path: string; body: unknown }[] = [];
  esJson.mockImplementation(async (_id: string, method: string, path: string, body?: unknown) => {
    if (path === "/_snapshot") return { backups: { type: "s3", settings: { bucket: "b" } } };
    if (path.startsWith("/_snapshot/backups/_all"))
      return {
        snapshots: [
          { snapshot: "nightly-1", uuid: "u1", indices: ["products", "orders"], state: "SUCCESS", start_time_in_millis: Date.now() - 3_600_000, duration_in_millis: 1200, shards: { total: 2, failed: 0, successful: 2 } },
        ],
      };
    if (path === "/_slm/policy") return {};
    if (path === "/_slm/status") return { operation_mode: "RUNNING" };
    if (method === "POST" && path.endsWith("/_restore")) {
      restores.push({ path, body });
      return { accepted: true };
    }
    if (path.startsWith("/restored-products,restored-orders/_recovery"))
      return { "restored-products": { shards: [{ stage: "DONE" }] }, "restored-orders": { shards: [{ stage: "DONE" }] } };
    throw new Error(`unexpected ${method} ${path}`);
  });
  render(<SnapshotsTab cluster={cluster} onOpenConsole={vi.fn()} />);

  await user.click(await screen.findByRole("button", { name: "nightly-1" }));
  await user.click(screen.getByRole("button", { name: "Restore" }));
  const form = screen.getByRole("heading", { name: "Restore" }).closest("form") as HTMLElement;

  // `products` is open: restoring over it is refused before anything is sent.
  expect(await within(form).findByText(/products is open: rename on restore/)).toBeInTheDocument();
  expect(within(form).getByRole("button", { name: "Restore" })).toBeDisabled();

  await user.click(within(form).getByRole("checkbox", { name: "Rename on restore" }));
  expect(within(form).queryByText(/is open/)).not.toBeInTheDocument();
  await user.click(within(form).getByRole("button", { name: "Restore" }));
  expect(restores).toEqual([{ path: "/_snapshot/backups/nightly-1/_restore", body: { rename_pattern: "(.+)", rename_replacement: "restored-$1" } }]);

  expect(await screen.findByRole("heading", { name: "Restored" })).toBeInTheDocument();
  expect(screen.getByText("restored-products").parentElement).toHaveTextContent("done");
  expect(screen.getByText("restored-orders").parentElement).toHaveTextContent("done");
});
