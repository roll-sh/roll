import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { DataTab } from "./data";

const api = vi.hoisted(() => ({ templateTables: vi.fn(), templateQuery: vi.fn() }));
vi.mock("@/lib/apps-api", async (orig) => ({ ...(await orig<typeof import("@/lib/apps-api")>()), appsApi: api }));

describe("DataTab", () => {
  it("opens a table on its first rows, keeping NULL apart and saying what was cut", async () => {
    api.templateTables.mockResolvedValue({ template: "mysql", cut: false, tables: [{ database: "app", name: "users", kind: "table", rows: 3 }] });
    api.templateQuery.mockResolvedValue({ template: "mysql", columns: ["id", "note"], rows: [["1", null], ["2", "NULL"]], cut: "rows", limit: 100, took_ms: 4 });
    render(<DataTab service="svc_1" env="production" template="mysql" />);
    await userEvent.click(await screen.findByRole("button", { name: /users/ }));
    await waitFor(() => expect(api.templateQuery).toHaveBeenCalledWith("svc_1", "production", "SELECT * FROM `app`.`users` LIMIT 100", 100));
    const cells = (await screen.findAllByRole("cell")).map((c) => c.textContent);
    expect(cells).toEqual(["1", "NULL", "2", "NULL"]);
    expect(screen.getAllByRole("cell")[1].querySelector(".text-subtle")).not.toBeNull();
    expect(screen.getAllByRole("cell")[3].querySelector(".text-subtle")).toBeNull();
    expect(screen.getByText(/the first 100: there are more/)).toBeInTheDocument();
  });
});
