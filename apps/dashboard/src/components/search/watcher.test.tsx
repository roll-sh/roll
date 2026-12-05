import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import type { SearchCluster } from "@/lib/search-api";
import { WatcherTab } from "./watcher";

const esJson = vi.hoisted(() => vi.fn());
vi.mock("@/lib/search-api", async (orig) => ({ ...(await orig<typeof import("@/lib/search-api")>()), esJson }));

const cluster = { id: "c1", name: "logs", flavor: "elasticsearch" } as unknown as SearchCluster;

it("creates a watch from a template, refusing a plain-http webhook, and deletes it once its name is typed", async () => {
  const user = userEvent.setup();
  const watches = new Map<string, Record<string, unknown>>();
  esJson.mockImplementation(async (_id: string, method: string, path: string, body?: Record<string, unknown>) => {
    if (path === "/_watcher/_query/watches") return { watches: [...watches].map(([_id, watch]) => ({ _id, watch, status: { state: { active: true } } })) };
    const id = decodeURIComponent(path.replace("/_watcher/watch/", ""));
    if (method === "PUT") return watches.set(id, body!), { created: true };
    if (method === "DELETE") return watches.delete(id), { found: true };
    throw new Error(`unexpected ${method} ${path}`);
  });
  render(<WatcherTab cluster={cluster} onOpenConsole={vi.fn()} />);

  await user.click(await screen.findByRole("button", { name: "New watch" }));
  const fill = async (name: string, text: string) => {
    const field = screen.getByRole("textbox", { name });
    await user.clear(field);
    await user.click(field);
    await user.paste(text);
  };
  await fill("Name", "checkout-errors");
  await fill("Index, data stream or pattern", "logs-checkout");
  await fill("Webhook (optional; else a log line)", "http://hooks.example.com/x");
  expect(screen.getByText("A webhook URL starting with https://.")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Create watch" })).toBeDisabled();

  await fill("Webhook (optional; else a log line)", "https://hooks.example.com/x");
  await user.click(screen.getByRole("button", { name: "Create watch" }));
  const made = watches.get("checkout-errors") as { trigger: unknown; input: { search: { request: { indices: string[] } } }; condition: unknown; actions: Record<string, { webhook?: { url: string } }> };
  expect(made.trigger).toEqual({ schedule: { interval: "5m" } });
  expect(made.input.search.request.indices).toEqual(["logs-checkout"]);
  expect(made.condition).toEqual({ compare: { "ctx.payload.hits.total": { gt: 10 } } });
  expect(made.actions.notify.webhook?.url).toBe("https://hooks.example.com/x");

  const row = (await screen.findByText("checkout-errors")).closest("tr") as HTMLElement;
  await user.click(within(row).getByRole("button", { name: "Delete" }));
  const confirm = screen.getByRole("button", { name: "Delete watch" });
  expect(confirm).toBeDisabled();
  await user.click(screen.getByRole("textbox", { name: /to confirm/ }));
  await user.paste("checkout-errors");
  await user.click(confirm);
  expect(watches.size).toBe(0);
  expect(await screen.findByText("Get told when something changes")).toBeInTheDocument();
});
