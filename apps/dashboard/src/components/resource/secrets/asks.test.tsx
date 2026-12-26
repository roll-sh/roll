import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { ApiError } from "@/lib/roll-api";
import { Approvals, askId } from "./asks";
import type { Ask } from "./data";

const address = vi.hoisted(() => ({ asked: {} as Record<string, string>, go: vi.fn() }));
const read = vi.hoisted(() => vi.fn());
vi.mock("../address", async (all) => ({ ...(await all<typeof import("../address")>()), usePageAddress: () => address }));
vi.mock("./read", async (all) => ({ ...(await all<typeof import("./read")>()), read }));
vi.mock("./who", () => ({ useWho: () => () => "iris" }));
vi.mock("./used", async (all) => ({ ...(await all<typeof import("./used")>()), useServices: () => ({ value: [] }) }));
vi.mock("./approvers", async (all) => ({ ...(await all<typeof import("./approvers")>()), useWaitsFor: () => () => undefined, useWhoCould: () => () => undefined }));

const change = (key: string, at: number) => ({ id: `req_${key}`, state: "applied", by: "usr_2", author: "usr_2", yours: false, at, message: "", items: [{ key, path: "/", type: "shared", what: ["changed"], from_fp: null, to_fp: null }], reviews: [], gates: [], approvals: 1, approvals_needed: 1 });
const ask = (key: string, at: number, more = {}) => ({ id: `req_${key}`, env: "production", by: "usr_2", yours: false, at, why: "", change: change(key, at), ...more }) as unknown as Ask;
const newest = [ask("NEW", 9), ask("LAST", 8, { next: "8:req_LAST" })];
const page = (value: Ask[] = newest, at = 1) => {
  const of = { envs: [{ slug: "production", name: "Production" }], secrets: [], opens: () => false, may: () => false, look: () => "open", asks: { at, value, again: async () => {} }, changed: () => {} };
  return <Approvals {...({ of, project: { id: "prj_1", name: "shop", resources: [] }, can: { manage: false } } as unknown as Parameters<typeof Approvals>[0])} />;
};
const show = (value?: Ask[]) => render(page(value));
beforeEach(() => (read.mockReset(), (address.asked = {})));

it("goes further back a page at a time, until there's nothing before", async () => {
  read.mockResolvedValueOnce({ requests: [change("OLD", 5)], next: "5:req_OLD" }).mockResolvedValueOnce({ requests: [change("FIRST", 1)] });
  show();
  expect(screen.queryByText("OLD")).toBeNull();
  fireEvent.click(screen.getByText("Show older"));
  await screen.findByText("OLD");
  fireEvent.click(screen.getByText("Show older"));
  await screen.findByText("FIRST");
  expect(read.mock.calls.map(([path]) => path.split("?")[1])).toEqual(["limit=50&before=8%3Areq_LAST", "limit=50&before=5%3Areq_OLD"]);
  expect(screen.queryByText("Show older")).toBeNull();
  expect(screen.getAllByText(/^(NEW|LAST|OLD|FIRST)$/).map((e) => e.textContent)).toEqual(["NEW", "LAST", "OLD", "FIRST"]);
});

it("never says that one still waits which somebody decided since", async () => {
  const waits = { ...change("OLD", 5), state: "open" };
  const old = ask("OLD", 5, { change: waits });
  read.mockResolvedValueOnce({ requests: [waits, change("FIRST", 1)] });
  const { rerender } = show([...newest, old]);
  fireEvent.click(screen.getByText("Show older"));
  await screen.findByText("FIRST");
  const order = () => [...document.querySelectorAll(".sk-asks")].map((e) => e.textContent!.match(/NEW|LAST|OLD|FIRST|Done/g))[0];
  expect(order()).toEqual(["OLD", "Done", "NEW", "LAST", "FIRST"]);

  // It isn't among what waits any more. Until it's read again nothing is said of it.
  let answer = (_: unknown) => {};
  read.mockReturnValueOnce(new Promise((r) => (answer = r)));
  rerender(page(newest, 2));
  expect(order()).toEqual(["Done", "NEW", "LAST", "FIRST"]);
  answer(change("OLD", 5));
  await waitFor(() => expect(order()).toEqual(["Done", "NEW", "LAST", "OLD", "FIRST"]));

  // Read as done further back, it's done, whatever it was before.
  cleanup();
  read.mockReturnValueOnce(new Promise(() => {}));
  const again = show([...newest, old]);
  again.rerender(page(newest, 2));
  read.mockResolvedValueOnce({ requests: [change("OLD", 5)] });
  fireEvent.click(screen.getByText("Show older"));
  await waitFor(() => expect(order()).toEqual(["Done", "NEW", "LAST", "OLD"]));
});

it("says to whoever asked that it was rejected, though it was read as open before", async () => {
  const mine = (state: string) => ({ ...change("MINE", 5), state, yours: true, approvals: 0 });
  read.mockResolvedValue(mine("rejected"));
  const { rerender } = show([...newest, ask("MINE", 5, { yours: true, change: mine("open") })]);
  const line = () => screen.queryByText("MINE")?.closest(".sk-fix")?.textContent;
  expect(line()).not.toMatch(/reject/i);
  rerender(page(newest, 2));
  await waitFor(() => expect(line()).toMatch(/reject/i));
  expect(document.querySelector(".sk-asks")!.textContent!.match(/NEW|LAST|MINE|Done/g)).toEqual(["MINE", "Done", "NEW", "LAST"]);
});

it("opens the request a mail's link names however old it is, and says so when there's none or they may not see it", async () => {
  address.asked = { ask: askId(ask("ANCIENT", 1)) };
  read.mockImplementation(async (path: string) => (path.endsWith("/environments/production/requests/req_ANCIENT") ? change("ANCIENT", 1) : Promise.reject(new ApiError("no such request", 404))));
  show();
  await screen.findByRole("heading", { name: "ANCIENT" });

  address.asked = { ask: "production:req_GONE" };
  show([]);
  await waitFor(() => expect(screen.getByText("There's no such request here.")).toBeTruthy());

  cleanup();
  read.mockRejectedValue(new ApiError("you may not read production", 403));
  address.asked = { ask: "production:req_CLOSED" };
  show();
  await screen.findByText("Couldn't read this request. You may not read production.");
  expect(document.querySelector(".sk-side")!.textContent).toBe("");
});
