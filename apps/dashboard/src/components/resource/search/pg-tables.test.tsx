import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { ApiError, api, type PgSchemaTable } from "@/lib/roll-api";
import { PgTables } from "./pg-tables";

afterEach(() => (cleanup(), vi.restoreAllMocks()));

const table = (name: string, bytes: number | null = 8192) => ({ id: name, schema: "public", name, kind: "table", key: ["id"], columns: [], bytes, rows: 1 }) as unknown as PgSchemaTable;

it("finds a table the server didn't list, by asking for its name", async () => {
  let awake = true;
  const start = vi.spyOn(api, "start").mockImplementation(async () => void (awake = true) as never);
  const schema = vi.spyOn(api, "schema").mockImplementation(async (_, name = "") => {
    if (!awake) throw new ApiError("asleep", 409, "asleep");
    if (name) return { tables: [table("tiny_notes")], total: 1, more: false, as_of: null };
    return { tables: [table("orders"), table("locked", null)], total: 6007, more: true, as_of: null };
  });
  const pick = vi.fn();
  render(<PgTables endpoint="ep_1" asleep={false} pick={pick} />);
  fireEvent.click(screen.getByLabelText("Table"));
  const field = await screen.findByPlaceholderText("Find one of 6,007 tables");
  // It falls asleep while the list is open.
  awake = false;
  fireEvent.change(field, { target: { value: "Tiny" } });
  expect(screen.queryByText("No table has that name")).toBeNull();
  fireEvent.click(await screen.findByRole("option", { name: /tiny_notes/ }));
  expect(pick.mock.calls[0]![0].name).toBe("tiny_notes");
  expect(schema.mock.calls.filter(([, name]) => name).every(([, name]) => name === "tiny")).toBe(true);
  expect(start).toHaveBeenCalledTimes(1);
});
