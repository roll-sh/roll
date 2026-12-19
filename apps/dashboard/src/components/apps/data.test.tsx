import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { type TableView, viewToSearch } from "@/lib/apps-browse";
import { askFor, DataTab } from "./data";

const api = vi.hoisted(() => ({ templateTables: vi.fn(), templateQuery: vi.fn(), savedQueries: vi.fn(), templateColumns: vi.fn(), queryHistory: vi.fn(() => Promise.resolve([])) }));
vi.mock("@/lib/apps-api", async (orig) => ({ ...(await orig<typeof import("@/lib/apps-api")>()), appsApi: api }));
const pg = vi.hoisted(() => ({ project: vi.fn() }));
vi.mock("@/lib/roll-api", async (orig) => ({ ...(await orig<typeof import("@/lib/roll-api")>()), api: pg }));
vi.mock("../link", () => ({ Link: ({ href, children, className }: { href: string; children: React.ReactNode; className?: string }) => <a href={href} className={className}>{children}</a> }));

describe("DataTab", () => {
  it("opens a table in its browser on its first page, keeping NULL apart, and sorts by a header's click", async () => {
    api.savedQueries.mockResolvedValue([]);
    api.templateTables.mockResolvedValue({ template: "mysql", cut: false, tables: [{ database: "app", name: "users", kind: "table", rows: 3 }] });
    api.templateColumns.mockResolvedValue({ template: "mysql", columns: ["id", "note"], cut: false });
    api.templateQuery.mockResolvedValue({ template: "mysql", columns: ["id", "note"], rows: [["1", null], ["2", "NULL"]], cut: "rows", limit: 100, took_ms: 4 });
    const onView = vi.fn();
    render(<DataTab service="svc_1" env="production" template="mysql" onView={onView} />);
    await userEvent.click(await screen.findByRole("button", { name: /users/ }));
    await waitFor(() => expect(api.templateQuery).toHaveBeenCalledWith("svc_1", "production", { browse: { table: "users", database: "app", sort: [], filters: [], offset: 0 } }, 100));
    const cells = (await screen.findAllByRole("cell")).map((c) => c.textContent);
    expect(cells).toEqual(["1", "NULL", "2", "NULL"]);
    expect(screen.getAllByRole("cell")[1].querySelector(".text-subtle")).not.toBeNull();
    expect(screen.getAllByRole("cell")[3].querySelector(".text-subtle")).toBeNull();
    expect(screen.getByText(/rows 1–2/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Next page" })).toBeEnabled();
    await userEvent.click(screen.getByRole("button", { name: "id" }));
    await waitFor(() => expect(api.templateQuery).toHaveBeenLastCalledWith("svc_1", "production", { browse: { table: "users", database: "app", sort: [{ column: "id" }], filters: [], offset: 0 } }, 100));
    expect(onView).toHaveBeenLastCalledWith({ db: "app", table: "users", sort: [{ column: "id" }], filters: [], page: 1 });
  });

  it("knows the table: a type under each header, the row estimate, and a foreign key's cell opening the row it references", async () => {
    api.savedQueries.mockResolvedValue([]);
    api.templateTables.mockResolvedValue({ template: "mysql", cut: false, tables: [{ database: "app", name: "orders", kind: "table", rows: 12400 }, { database: "crm", name: "people", kind: "table", rows: 9 }] });
    api.templateColumns.mockResolvedValue({
      template: "mysql",
      columns: ["id", "user_id"],
      fields: [
        { name: "id", type: "int", nullable: false, primary_key: true },
        { name: "user_id", type: "int", nullable: true, primary_key: false, references: { database: "crm", table: "people", column: "id" } },
      ],
      cut: false,
    });
    api.templateQuery.mockResolvedValue({ template: "mysql", columns: ["id", "user_id"], rows: [["1", "7"], ["2", null]], cut: "rows", limit: 100, took_ms: 4 });
    const onView = vi.fn();
    render(<DataTab service="svc_1" env="production" template="mysql" onView={onView} />);
    await userEvent.click(await screen.findByRole("button", { name: /orders/ }));
    expect(await screen.findByText(/rows 1–2 of ~12,400/)).toBeInTheDocument();
    expect(screen.getAllByText("int")).toHaveLength(2);
    await userEvent.click(await screen.findByRole("button", { name: "7" }));
    const to: TableView = { db: "crm", table: "people", sort: [], filters: [{ column: "id", op: "eq", value: "7" }], page: 1 };
    expect(onView).toHaveBeenLastCalledWith(to);
    expect(viewToSearch(to)).toEqual({ table: "people", db: "crm", where: "id:eq:7" });
    expect(screen.getAllByRole("cell")[3].querySelector("button")).toBeNull();
  });

  it("shows a foreign key into a table the reader can't open as text, not a link", async () => {
    api.savedQueries.mockResolvedValue([]);
    api.templateTables.mockResolvedValue({ template: "mysql", cut: false, tables: [{ database: "app", name: "orders", kind: "table", rows: 2 }] });
    api.templateColumns.mockResolvedValue({ template: "mysql", columns: ["user_id"], fields: [{ name: "user_id", type: "int", nullable: false, primary_key: false, references: { database: "crm", table: "people", column: "id" } }], cut: false });
    api.templateQuery.mockResolvedValue({ template: "mysql", columns: ["user_id"], rows: [["7"]], cut: null, limit: 100, took_ms: 4 });
    render(<DataTab service="svc_1" env="production" template="mysql" onView={vi.fn()} />);
    await userEvent.click(await screen.findByRole("button", { name: /orders/ }));
    expect(await screen.findByTitle("in crm.people, which this view can't open")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "7" })).toBeNull();
  });

  it("completes a table's name as it's typed, and its columns after it", async () => {
    api.savedQueries.mockResolvedValue([]);
    api.templateTables.mockResolvedValue({ template: "mysql", cut: false, tables: [{ database: "app", name: "users", kind: "table", rows: 3 }] });
    api.templateColumns.mockResolvedValue({ template: "mysql", columns: ["id", "email"], cut: false });
    render(<DataTab service="svc_1" env="production" template="mysql" />);
    await screen.findByRole("button", { name: /users/ });
    const box = screen.getByLabelText("Query");
    await userEvent.type(box, "SELECT * FROM us");
    expect(await screen.findByRole("option", { name: /users/ })).toBeInTheDocument();
    await userEvent.keyboard("{Enter}");
    expect(box).toHaveValue("SELECT * FROM users");
    await userEvent.type(box, " WHERE em");
    await userEvent.keyboard("{Tab}");
    expect(box).toHaveValue("SELECT * FROM users WHERE email");
    expect(api.templateColumns).toHaveBeenCalledTimes(1);
  });

  it("points a linked roll Postgres at its console on the environment's branch, and reads it through roll apps on its source, with its saved queries, tables and columns", async () => {
    const branch = (id: string, parent: string | null, ep: string) => ({ id, project_id: "prj_1", name: id === "br_main" ? "main" : "env-staging", parent_id: parent, created_at: 0, endpoint: { id: ep, state: "running" }, connection_uri: null, app_connection_uri: null, storage_bytes: null });
    pg.project.mockResolvedValue({ id: "prj_1", name: "orders", pg_version: 18, region: "local", created_at: 0, tenant_superuser: true, branches: [branch("br_main", null, "ep_main"), branch("br_env", "br_main", "ep_env")] });
    api.savedQueries.mockResolvedValue([]);
    api.templateQuery.mockResolvedValue({ template: "postgres", columns: ["n"], rows: [["3"]], cut: null, limit: 500, took_ms: 2 });
    api.templateTables.mockResolvedValue({ template: "postgres", cut: false, tables: [{ database: "public", name: "users", kind: "table", rows: 3 }, { database: "sales", name: "orders", kind: "view", rows: null }] });
    api.templateColumns.mockResolvedValue({ template: "postgres", columns: ["id"], cut: false });
    render(<DataTab service="svc_1" env="staging" postgres={[{ ref: "prj_1", branch: "br_env" }]} />);
    expect(await screen.findByRole("link", { name: "Open in Postgres" })).toHaveAttribute("href", "/dashboard/databases?project=prj_1&branch=br_env");
    await userEvent.click(screen.getByRole("button", { name: "Query (read-only)" }));
    await userEvent.type(screen.getByLabelText("Query orders"), "SELECT count(*) AS n FROM users WHERE id > 0");
    await userEvent.click(screen.getByRole("button", { name: "Run" }));
    await waitFor(() => expect(api.templateQuery).toHaveBeenCalledWith("svc_1", "staging", { query: "SELECT count(*) AS n FROM users WHERE id > 0", source: "pg:prj_1" }, 500));
    expect(api.savedQueries).toHaveBeenCalledWith("svc_1", "staging", "pg:prj_1");
    expect((await screen.findAllByRole("cell")).map((c) => c.textContent)).toEqual(["3"]);
    expect(api.templateTables).toHaveBeenCalledWith("svc_1", "staging", "pg:prj_1");
    expect(screen.getByRole("button", { name: /sales\.orders/ })).toBeInTheDocument();
    expect(api.templateColumns).toHaveBeenCalledWith("svc_1", "staging", "users", { source: "pg:prj_1", schema: "public" });
  });

  it("runs a saved query by its id only while the box still holds its text", () => {
    const saved = { id: "sq_1", name: "active", query: "SELECT 1", created_at: 0, updated_at: 0, version: 1, source: "template" };
    expect(askFor("SELECT 1", saved)).toEqual({ saved: "sq_1" });
    expect(askFor("SELECT 2", saved)).toEqual({ query: "SELECT 2" });
    expect(askFor("SELECT 1", undefined)).toEqual({ query: "SELECT 1" });
  });
});
