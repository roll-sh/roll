import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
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
const desk = (over: { values?: boolean; state?: string; asked?: Desk["asked"]; template?: string } = {}) => {
  const id = `svc_${++at}`;
  return {
    app: { id, name: "production", at: `/v1/apps/services/${id}/environments/production`, acting: null, env: { value: { state: over.state ?? "running", active: { id: "dep_1" }, instances: [{ state: over.state ?? "running" }] } }, service: { value: { name: "db", template: over.template ?? "mysql", links: [], environments: [{ name: "production" }] } }, act: { wake: vi.fn() } },
    asked: over.asked ?? {},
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

it("reads a table in the order its link says, and Shift adds a column to it", async () => {
  const field = (name: string, type: string, primary_key = false) => ({ name, type, nullable: false, primary_key });
  vi.spyOn(appsApi, "templateColumns").mockResolvedValue({ columns: ["id", "status", "created_at"], fields: [field("id", "bigint", true), field("status", "varchar(20)"), field("created_at", "datetime")], cut: false } as never);
  const rows = vi.spyOn(appsApi, "templateQuery").mockResolvedValue({ columns: ["id", "status", "created_at"], rows: [[1, "paid", "2026-12-01 10:00:00"]], cut: null } as never);
  const open = async (sort?: string) => {
    const d = desk({ asked: { table: "app/orders", sort } });
    const { unmount } = render(<Data desk={d} />);
    fireEvent.click(await screen.findByRole("button", { name: "Rows" }));
    const head = await screen.findByRole("button", { name: /^created_at/ });
    fireEvent.click(head, { shiftKey: true });
    unmount();
    return [rows.mock.lastCall![2], d.go] as const;
  };
  const [read, went] = await open("status");
  expect(read).toMatchObject({ browse: { sort: [{ column: "status", desc: false }] } });
  expect(went).toHaveBeenCalledWith({ sort: "status,created_at" }, true);
  const [both] = await open("status,-created_at");
  expect(both).toMatchObject({ browse: { sort: [{ column: "status", desc: false }, { column: "created_at", desc: true }] } });
  // No two rows share a key, so nothing could count after the usual order.
  const [usual, alone] = await open();
  expect(usual).toMatchObject({ browse: { sort: [{ column: "id", desc: true }] } });
  expect(alone).toHaveBeenCalledWith({ sort: "created_at" }, true);
});

it("asks a collection only for an order its first documents have, and an empty one for none", async () => {
  const field = (name: string) => ({ name, type: "objectId", nullable: false, primary_key: name === "_id" });
  const names = vi.spyOn(appsApi, "templateColumns").mockResolvedValue({ columns: ["_id"], fields: [field("_id")], cut: false } as never);
  const rows = vi.spyOn(appsApi, "templateQuery").mockResolvedValue({ columns: ["_id", "total"], rows: [["65a0", 12]], cut: null } as never);
  const open = async (sort?: string) => {
    render(<Data desk={desk({ asked: { table: "app/orders", sort }, template: "mongodb" })} />);
    fireEvent.click(await screen.findByRole("button", { name: "Documents" }));
  };
  await open("-total");
  expect(await screen.findByRole("button", { name: /_id/ })).toBeTruthy();
  expect(screen.queryByRole("button", { name: /total/ })).toBeNull();
  expect(rows.mock.lastCall![2]).toMatchObject({ browse: { sort: [{ column: "_id", desc: true }] } });
  cleanup();
  names.mockResolvedValue({ columns: [], fields: [], cut: false } as never);
  rows.mockResolvedValue({ columns: [], rows: [], cut: null } as never);
  await open();
  await screen.findByText("No documents yet");
  expect(rows.mock.lastCall![2]).toMatchObject({ browse: { sort: [] } });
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
