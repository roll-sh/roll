import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useState } from "react";
import { beforeEach, expect, it, vi } from "vitest";
import { ServerlessList } from "@/components/serverless-list";
import { forgetKnown } from "@/lib/known";
import type { ServerlessKind } from "@/lib/serverless-databases";
import { serverlessApi } from "@/lib/serverless-databases";
import { serverlessFake, type Answered } from "@/test/serverless-fake";
import { product as mysql } from "../mysql/product";
import { OpenCard } from "../open";
import type { Can } from "../page";
import { product as sqlite } from "../sqlite/product";
import { PageHere, useDatabase } from "./data";
import { Overview } from "./overview";
import { Past } from "./past-place";
import type { Product } from "./product";
import { Sql, Tables } from "./sql";
import { GoneServerless } from "./deleted";

const { address, confirm } = vi.hoisted(() => ({ address: { asked: {} as Record<string, string>, tell: () => {} }, confirm: vi.fn(async (_: string, __?: object) => true) }));
vi.mock("@/components/mark-state", () => ({ useMarkBusy: () => {} }));
vi.mock("@/components/app-shell", () => ({ AppShell: ({ children }: { children: React.ReactNode }) => children }));
vi.mock("@/components/confirm-dialog", () => ({ confirmAction: confirm }));
const go = (change: Record<string, string | null>) => {
  const next = Object.fromEntries(Object.entries({ ...address.asked, ...change }).filter(([, v]) => v !== null)) as Record<string, string>;
  address.asked = next;
  address.tell();
};
vi.mock("../address", async (real) => ({ ...(await real<object>()), usePageAddress: () => ({ asked: address.asked, go, link: () => "/", leave: () => {} }) }));

let fake: ReturnType<typeof serverlessFake>;
let answer: (sql: string) => Answered;
let products: string[];
beforeEach(() => {
  forgetKnown();
  address.asked = {};
  products = ["sqlite", "mysql"];
  confirm.mockClear();
  answer = () => ({ columns: ["n"], rows: [[1]] });
  fake = serverlessFake({ answer: (sql) => answer(sql) });
  vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener: () => {}, removeEventListener: () => {} }));
  vi.stubGlobal("fetch", async (input: string | URL | Request, init?: RequestInit) => {
    if (new URL(String(input instanceof Request ? input.url : input), "http://roll").pathname === "/v1/info") return new Response(JSON.stringify({ products }), { headers: { "content-type": "application/json" } });
    return fake.fetch(input, init);
  });
});

const may: Can = { change: true, manage: true, contents: true, in: () => may, anywhere: { change: true, manage: true, contents: true }, ask: { change: false, manage: false, contents: false } };
function Page({ of, id, children }: { of: Product; id: string; children: React.ReactNode }) {
  const [, again] = useState(0);
  address.tell = () => again((n) => n + 1);
  const { page } = useDatabase(of, id, may);
  return (
    <OpenCard value={{ card: { ref: id, kind: of.kind, name: "shop" }, can: may, usedBy: [], actions: [], close: () => {}, project: { id: "", resources: [] } } as never}>
      <PageHere value={page}>{page && children}</PageHere>
    </OpenCard>
  );
}
const show = (kind: ServerlessKind, id: string, place: React.ReactNode) => render(<Page of={(kind === "sqlite" ? sqlite : mysql) as unknown as Product} id={id}>{place}</Page>);
const press = (name: string | RegExp) => act(async () => void fireEvent.click(screen.getByRole("button", { name })));

it.each([
  ["sqlite", /DATABASE_AUTH_TOKEN="rlsq_secret/],
  ["mysql", /DATABASE_URL="mysql:\/\/app:rlmy_secret\d+@/],
] as const)("leads with the agent's way, and shows what a new %s database came with once", async (kind, secret) => {
  const { id } = await serverlessApi.create(kind, "shop");
  const first = show(kind, id, <Overview />);
  expect(await screen.findByText(new RegExp(`claude mcp add .*/v1/mcp\\?toolsets=${kind}`))).toBeVisible();
  await press(".env");
  // Covered until somebody wants to see it.
  expect(first.container.textContent).not.toMatch(secret);
  await press("Show");
  expect(first.container.textContent).toMatch(secret);
  await press("Done");
  expect(first.container.textContent).not.toMatch(secret);
  expect(screen.getByRole("button", { name: kind === "sqlite" ? "Make a token" : "Make a user" })).toBeVisible();
});

it("makes a token for an app, and says why it couldn't", async () => {
  const db = fake.add("mysql", { name: "shop" });
  fake.login(db, "web");
  const { container } = show("mysql", db.id, <Overview />);
  await screen.findByText(/claude mcp add/);
  await press(".env");
  await press("Make a user");
  expect(await screen.findByRole("alert")).toHaveTextContent("The database has a user web.");
  fireEvent.change(screen.getByRole("textbox", { name: "What it's for" }), { target: { value: "worker" } });
  await press("Make a user");
  await press("Show");
  expect(container.textContent).toMatch(/mysql:\/\/worker:rlmy_secret/);
});

it("runs what only reads as that, several as one transaction, and asks before a table goes", async () => {
  const db = fake.add("sqlite", { name: "shop", last_used_ms: 1, schema: { tables: [{ name: "orders", kind: "table", sql: "", columns: [{ name: "id", type: "INTEGER", not_null: false, default: null, primary_key: 1, generated: false }], indexes: [], foreign_keys: [] }] } });
  show("sqlite", db.id, <Sql />);
  const type = async (sql: string) => {
    fireEvent.change(await screen.findByRole("textbox", { name: "SQL" }), { target: { value: sql } });
  };
  await type("select 1; select 2");
  await press(/^Run/);
  expect(fake.queries.at(-1)).toEqual({ id: db.id, statements: ["select 1", "select 2"], read_only: true });
  await type("drop table orders");
  await press(/^Run on shop/);
  expect(confirm.mock.calls[0][0]).toBe("Run it on shop? It drops the table orders. For 7 days, backups can bring back what was there.");
  expect(fake.queries.at(-1)).toMatchObject({ statements: ["drop table orders"], read_only: false });
  // The table that was meant is offered.
  answer = () => ({ error: "no such table: ordrs", code: "SQLITE_ERROR" });
  await type("select * from ordrs");
  await press(/^Run/);
  expect(await screen.findByRole("alert")).toHaveTextContent("No such table: ordrs");
  await press("Use orders");
  expect(screen.getByRole("textbox", { name: "SQL" })).toHaveValue("select * from orders");
});

it("shows a table's rows only once somebody asks, and what points at it", async () => {
  const column = (name: string, primary_key = 0) => ({ name, type: "INTEGER", not_null: false, default: name === "total" ? "42" : null, primary_key, generated: false });
  const db = fake.add("sqlite", {
    name: "shop",
    last_used_ms: 1,
    schema: {
      tables: [
        { name: "customers", kind: "table", sql: "", columns: [column("id", 1)], indexes: [], foreign_keys: [] },
        { name: "orders", kind: "table", sql: "", columns: [column("id", 1), column("customer"), column("total")], indexes: [], foreign_keys: [{ columns: ["customer"], table: "customers", references: [null], on_update: "", on_delete: "" }] },
      ],
    },
  });
  address.asked = { table: "customers" };
  answer = () => ({ columns: ["id"], rows: [["7"]] });
  show("sqlite", db.id, <Tables />);
  // Without its columns named, the key leads to the other table's own.
  expect(await screen.findByText("Points here")).toBeVisible();
  expect(screen.getByRole("button", { name: "orders" })).toBeVisible();
  expect(fake.queries).toEqual([]);
  await press("Rows");
  expect(await screen.findByText("7")).toBeVisible();
  expect(fake.queries.every((q) => q.read_only)).toBe(true);
});

it("makes a branch and opens it, and finds one of its own by its address", async () => {
  const db = fake.add("sqlite", { name: "shop", created_ms: Date.now() - 86_400_000 * 9, last_used_ms: 1 });
  const page = show("sqlite", db.id, <Past />);
  await screen.findByRole("button", { name: "New branch" });
  await press("New branch");
  fireEvent.change(screen.getByRole("textbox", { name: "The branch's name" }), { target: { value: "try it" } });
  await press("Make branch");
  const branch = fake.all.sqlite[0];
  expect(branch).toMatchObject({ name: "try-it", parent_id: db.id });
  await waitFor(() => expect(address.asked).toEqual({ branch: branch.id }));
  page.unmount();
  // A branch of the branch isn't in the first one's list.
  const under = fake.add("sqlite", { name: "deeper", parent_id: branch.id, last_used_ms: 1 });
  address.asked = { branch: under.id };
  show("sqlite", db.id, <Past />);
  expect(await screen.findByRole("button", { name: "Branch deeper" })).toBeVisible();
});

it("brings a database back from the list, and shows no dead page where it doesn't run", async () => {
  const db = fake.add("mysql", { name: "old-shop", deleted_ms: 1, purge_ms: Date.now() + 86_400_000 });
  for (let i = 0; i < 130; i++) fake.add("mysql", { name: `tenant-${i}` });
  const list = render(<ServerlessList kind="mysql" />);
  await screen.findByRole("link", { name: "tenant-129" });
  expect(within(screen.getByRole("list")).getAllByRole("listitem")).toHaveLength(100);
  await press("Show more");
  await waitFor(() => expect(screen.getAllByRole("listitem")).toHaveLength(130));
  await press("Deleted");
  fireEvent.click(await screen.findByRole("button", { name: "Bring it back" }));
  await waitFor(() => expect(db.deleted_ms).toBeNull());
  list.unmount();
  forgetKnown();
  products = ["postgres"];
  render(<ServerlessList kind="mysql" />);
  expect(await screen.findByText("This roll doesn't run MySQL.")).toBeVisible();
});

it("offers the way back on a card whose database was deleted somewhere else, and only while there's one", async () => {
  const db = fake.add("sqlite", { name: "shop", deleted_ms: Date.now(), purge_ms: Date.now() + 86_400_000 });
  const card = (id: string) => (
    <OpenCard value={{ card: { ref: id, kind: "sqlite", name: "shop" }, can: may, usedBy: [], actions: [], close: () => {}, project: { id: "", resources: [] } } as never}>
      <GoneServerless fallback={<p>It can&apos;t be brought back.</p>} />
    </OpenCard>
  );
  const page = render(card(db.id));
  fireEvent.click(await screen.findByRole("button", { name: "Bring it back" }));
  await waitFor(() => expect(db.deleted_ms).toBeNull());
  page.unmount();
  render(card("sq-gone"));
  expect(await screen.findByText("It can't be brought back.")).toBeVisible();
});
