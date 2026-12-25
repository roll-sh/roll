import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { ConfirmHost } from "@/components/confirm-dialog";
import { appsApi, type SavedQuery } from "@/lib/apps-api";
import { callQuiet } from "@/lib/roll-api";
import type { Desk } from "./desk";
import { Data } from "./stored-place";
import { Links } from "./stored-saved";

vi.mock("../people", () => ({ AskAdmins: () => null }));
vi.mock("@/lib/roll-api", async (original) => ({ ...(await original<object>()), callQuiet: vi.fn() }));

let at = 0;
/** A MySQL as its page has it. Its own address each time, so nothing is known of it yet. */
const desk = (over: { values?: boolean; state?: string } = {}) => {
  const id = `svc_${++at}`;
  return {
    app: { id, name: "production", at: `/v1/apps/services/${id}/environments/production`, acting: null, env: { value: { state: over.state ?? "running", active: { id: "dep_1" }, instances: [{ state: over.state ?? "running" }] } }, service: { value: { name: "db", template: "mysql", links: [], environments: [{ name: "production" }] } }, act: { wake: vi.fn() } },
    asked: {},
    rights: { values: over.values ?? true, deploy: true, manage: true },
    who: () => ({ name: "maya" }),
    go: vi.fn(),
    press: vi.fn(),
    people: [],
  } as unknown as Desk;
};
beforeEach(() => {
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  Element.prototype.scrollIntoView = () => {};
  vi.mocked(callQuiet).mockReset().mockResolvedValue({ template: "mysql", cut: false, tables: [{ database: "app", name: "orders", kind: "table", rows: 12000 }] });
});

it("opens with names only, and reads no rows until somebody picks a table", async () => {
  const rows = vi.spyOn(appsApi, "templateQuery");
  const columns = vi.spyOn(appsApi, "templateColumns");
  const d = desk();
  render(<Data desk={d} />);
  fireEvent.click(await screen.findByText("orders"));
  expect(d.go).toHaveBeenCalledWith({ table: "app/orders", sort: null, show: null });
  expect(rows).not.toHaveBeenCalled();
  expect(columns).not.toHaveBeenCalled();
});

it("gives nobody a way to rows or queries who can't see what's stored", async () => {
  const d = desk({ values: false });
  render(<Data desk={d} />);
  fireEvent.click(await screen.findByText("orders"));
  expect(d.go).not.toHaveBeenCalled();
  expect(screen.queryByRole("button", { name: "Queries" })).toBeNull();
});

it("asks a sleeping database nothing, since that would wake it", async () => {
  render(<Data desk={desk({ state: "sleeping" })} />);
  await new Promise((done) => setTimeout(done, 20));
  expect(callQuiet).not.toHaveBeenCalled();
});

it("makes no public link before somebody saw what it gives away and said yes", async () => {
  vi.spyOn(appsApi, "queryLinks").mockResolvedValue([]);
  const add = vi.spyOn(appsApi, "addQueryLink").mockResolvedValue({ id: "ql_1", url: "https://roll.test/x", created_at: Date.now(), expires_at: Date.now() + 864e5, reads: 0 } as never);
  const query = { id: "sq_1", name: "By day", query: "select day, total from orders" } as SavedQuery;
  const props = { desk: desk(), query, links: [], heard: () => {}, close: () => {}, all: false, run: <button>Run it</button> };
  const { rerender } = render(<><Links {...props} /><ConfirmHost /></>);
  expect(screen.queryByRole("button", { name: "Make a link" })).toBeNull();
  rerender(<><Links {...props} gives={["day", "total"]} /><ConfirmHost /></>);
  fireEvent.click(screen.getByRole("button", { name: "Make a link" }));
  expect(await screen.findByText(/sees day and total, without signing in, for a day/)).toBeTruthy();
  expect(add).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "Make the link" }));
  await waitFor(() => expect(add).toHaveBeenCalledWith(props.desk.app.id, "production", "sq_1", { days: 1, max_age: 300 }));
});
