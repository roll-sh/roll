import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import type { BrowserKey, SearchCluster } from "@/lib/search-api";
import { BrowserSearch } from "./browser";

const api = vi.hoisted(() => ({ browserKeys: vi.fn(), createBrowserKey: vi.fn(), revokeBrowserKey: vi.fn(), update: vi.fn() }));
vi.mock("@/lib/search-api", async (orig) => ({ ...(await orig<typeof import("@/lib/search-api")>()), searchApi: api }));

const cluster = { id: "c1", name: "shop", host: "shop.search.test", url: "https://shop.search.test", flavor: "elasticsearch", cors: null, ip_allowlist: [] } as unknown as SearchCluster;
const KEY = "YnJvd3Nlci1rZXktb25jZQ==";

it("makes a read-only browser key for one search application, shown once, and revokes it", async () => {
  const user = userEvent.setup();
  const keys: BrowserKey[] = [];
  api.browserKeys.mockImplementation(async () => ({ keys: keys.map((k) => ({ ...k })) }));
  api.createBrowserKey.mockImplementation(async (_c: string, req: { name: string; application: string; filter: Record<string, unknown>; rate_limit: BrowserKey["rate_limit"] }) => {
    const k: BrowserKey = { id: "bk_1", name: req.name, application: req.application, filter: req.filter, rate_limit: req.rate_limit, created_at: 1_764_900_000, expires_at: null };
    keys.push(k);
    return { ...k, api_key: KEY, url: cluster.url };
  });
  api.revokeBrowserKey.mockImplementation(async () => {
    keys.length = 0;
    return null;
  });
  render(<BrowserSearch cluster={cluster} busy={null} run={vi.fn()} />);

  await user.click(screen.getByRole("button", { name: "Show keys" }));
  expect(await screen.findByText("No browser keys yet.")).toBeInTheDocument();

  const fill = async (field: HTMLElement, text: string) => {
    await user.click(field);
    await user.paste(text);
  };
  await fill(screen.getByRole("textbox", { name: "Name" }), "shop search");
  await fill(screen.getByRole("textbox", { name: "Search application" }), "shop-search");
  // A filter that isn't JSON is refused here, before anything is made.
  await fill(screen.getByRole("textbox", { name: /Filter/ }), "public: true");
  await user.click(screen.getByRole("button", { name: "Create browser key" }));
  expect(await screen.findByText(/The filter isn't JSON/)).toBeInTheDocument();
  expect(api.createBrowserKey).not.toHaveBeenCalled();

  await user.clear(screen.getByRole("textbox", { name: /Filter/ }));
  await fill(screen.getByRole("textbox", { name: /Filter/ }), '{"term": {"public": true}}');
  await user.click(screen.getByRole("button", { name: "Create browser key" }));
  expect(api.createBrowserKey).toHaveBeenCalledWith("c1", {
    name: "shop search",
    application: "shop-search",
    filter: { term: { public: true } },
    expires_in_s: undefined,
    rate_limit: { per_minute: 600, per_ip_per_minute: 60 },
    derivable: undefined,
  });

  const once = (await screen.findByText("shown once")).parentElement!.parentElement as HTMLElement;
  expect(once).not.toHaveTextContent(KEY);
  await user.click(within(once).getByRole("button", { name: "Reveal" }));
  expect(once).toHaveTextContent(KEY);
  await user.click(within(once).getByRole("button", { name: "I've saved it" }));
  expect(document.body).not.toHaveTextContent(KEY);

  const row = (await screen.findByText("bk_1")).closest("tr") as HTMLElement;
  expect(row).toHaveTextContent('{"term":{"public":true}}');
  await user.click(within(row).getByRole("button", { name: "Revoke" }));
  expect(row).toHaveTextContent("Pages using it fail at once.");
  await user.click(within(row).getByRole("button", { name: "Revoke" }));
  expect(api.revokeBrowserKey).toHaveBeenCalledWith("c1", "bk_1");
  expect(await screen.findByText("No browser keys yet.")).toBeInTheDocument();
});
