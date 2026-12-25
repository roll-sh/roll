import { act, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import type { NosqlDb } from "@/lib/nosql-api";
import { useBranches, type Nosql } from "./data";

vi.mock("../address", async (all) => ({ ...(await all<object>()), usePageAddress: () => ({ asked: {}, go: () => {}, link: () => "" }) }));
vi.mock("../open", async (all) => ({ ...(await all<object>()), useOpenCard: () => ({ project: { id: "prj_1", resources: [] } }) }));
vi.mock("@/components/confirm-dialog", () => ({ confirmAction: async () => true }));

const db = (id: string, name: string, parent_id: string | null) => ({ id, name, parent_id, masking: {}, settings: {}, state: "idle", created_at: 1 }) as unknown as NosqlDb;
const [root, dev] = [db("n1", "shop", null), db("n2", "dev", "n1")];

it("changes nothing of a branch while it's being reset, and can again afterwards", async () => {
  let done = () => {};
  const changed: string[] = [];
  globalThis.fetch = vi.fn(async (url: string, init: RequestInit = {}) => {
    const { pathname } = new URL(url, "http://roll.test");
    if (pathname.endsWith("/reset")) await new Promise<void>((go) => (done = go));
    if (init.method === "PATCH") changed.push(pathname.split("/").at(-1)!);
    return new Response(JSON.stringify(pathname.endsWith("/databases") ? [root, dev] : dev), { status: 200, headers: { "content-type": "application/json" } });
  }) as unknown as typeof fetch;
  let here: Nosql | null = null;
  const Page = () => ((here = useBranches(root, async () => {})), (<p>{here?.all.length} {here?.doing.n2?.says}</p>));
  render(<Page />);
  await screen.findByText("2");
  // What undoes an earlier change is from before the reset, as this is.
  const before = here!;
  let reset = Promise.resolve();
  await act(async () => void (reset = before.reset(dev)));
  await screen.findByText("2 Resetting");
  await expect(before.hide(dev, "shop.carts.email", "mask_default()")).rejects.toThrow("dev is being reset. You can change this once that's done.");
  await expect(before.change(dev, { read_only: true })).rejects.toThrow("dev is being reset");
  expect(changed).toEqual([]);
  await before.change(root, { read_only: true });
  await act(async () => (done(), await reset));
  await before.change(dev, { read_only: true });
  expect(changed).toEqual(["n1", "n2"]);
});
