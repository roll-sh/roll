import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import type { SearchCluster, SearchKeyInfo } from "@/lib/search-api";
import { ApiKeys } from "./api-keys";

const api = vi.hoisted(() => ({ createKey: vi.fn(), revokeKey: vi.fn() }));
const esJson = vi.hoisted(() => vi.fn());
vi.mock("@/lib/search-api", async (orig) => ({ ...(await orig<typeof import("@/lib/search-api")>()), searchApi: api, esJson }));

const cluster = { id: "c1", name: "shop", url: "https://shop.search.test", flavor: "elasticsearch" } as unknown as SearchCluster;
const KEY = "a2V5LXNob3duLW9uY2UtOTk=";

it("creates a key shown once, lists the cluster's keys, and revokes one after a second click", async () => {
  const user = userEvent.setup();
  const keys: SearchKeyInfo[] = [{ id: "k_old", name: "old worker", creation: Date.UTC(2026, 10, 1), invalidated: false, role_descriptors: {} }];
  esJson.mockImplementation(async (_id: string, method: string, path: string) => {
    if (method === "GET" && path === "/_security/api_key") return { api_keys: keys.map((k) => ({ ...k })) };
    throw new Error(`unexpected ${method} ${path}`);
  });
  api.createKey.mockImplementation(async (_c: string, name: string) => {
    keys.push({ id: "k_new", name, creation: Date.UTC(2026, 11, 5), invalidated: false, role_descriptors: { roll_link: {} } });
    return { id: "k_new", name, api_key: KEY, url: cluster.url, expires_at: Date.UTC(2027, 0, 4) / 1000 };
  });
  api.revokeKey.mockImplementation(async (_c: string, id: string) => {
    keys.splice(keys.findIndex((k) => k.id === id), 1);
    return null;
  });
  render(<ApiKeys cluster={cluster} />);

  await user.click(screen.getByRole("button", { name: "Show keys" }));
  expect(await screen.findByText("old worker")).toBeInTheDocument();

  await user.type(screen.getByRole("textbox", { name: "Name" }), "ingest worker");
  await user.selectOptions(screen.getByRole("combobox", { name: "Expires" }), "30 days");
  await user.click(screen.getByRole("button", { name: "Create key" }));
  expect(api.createKey).toHaveBeenCalledWith("c1", "ingest worker", "data", 30 * 86_400);

  // Masked until revealed; the list picks the new key up with its access.
  const once = (await screen.findByText("shown once")).parentElement!.parentElement as HTMLElement;
  expect(once).not.toHaveTextContent(KEY);
  await user.click(within(once).getByRole("button", { name: "Reveal" }));
  expect(once).toHaveTextContent(KEY);
  const row = (await screen.findByText("k_new")).closest("tr") as HTMLElement;
  expect(row).toHaveTextContent("Data");
  expect(row).not.toHaveTextContent(KEY);

  await user.click(screen.getByRole("button", { name: "I've saved it" }));
  expect(screen.queryByText("shown once")).not.toBeInTheDocument();
  expect(document.body).not.toHaveTextContent(KEY);

  const old = screen.getByText("old worker").closest("tr") as HTMLElement;
  await user.click(within(old).getByRole("button", { name: "Revoke" }));
  expect(old).toHaveTextContent("Clients using it fail at once.");
  expect(api.revokeKey).not.toHaveBeenCalled();
  await user.click(within(old).getByRole("button", { name: "Revoke" }));
  expect(api.revokeKey).toHaveBeenCalledWith("c1", "k_old");
  await vi.waitFor(() => expect(screen.queryByText("old worker")).not.toBeInTheDocument());
  expect(screen.getByText("ingest worker")).toBeInTheDocument();
});
