import { useState } from "react";
import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it } from "vitest";
import { Grid } from "./grid";
import { beside, orderIn, orderOf } from "./order";

const columns = ["id", "status", "made, at", "total"].map((name) => ({ name }));
const rows = [["1", "paid", "May", "9"]];
function Orders({ several }: { several: boolean }) {
  const [asked, ask] = useState<string | null>(null);
  const order = orderOf(asked ?? undefined, (column) => columns.some((c) => c.name === column));
  return (
    <>
      <output>{asked}</output>
      <Grid label="Orders" columns={columns} rows={rows} sort={order} onSort={(column) => ask(orderIn([{ column, desc: false }]))} onBeside={several ? (column) => ask(orderIn(beside(order, column))) : undefined} open={() => {}} />
    </>
  );
}

it("sorts by a second column with Shift, from the keyboard too, only where a page offers it", () => {
  const { rerender } = render(<Orders several />);
  const head = (name: string) => screen.getByRole("button", { name: new RegExp("^" + name) });
  const asked = () => screen.getByRole("status").textContent;

  fireEvent.click(head("status"));
  expect([asked(), head("status").textContent]).toEqual(["status", "status"]);
  fireEvent.click(head("made, at"), { shiftKey: true });
  expect([asked(), head("status").textContent, head("made, at").textContent]).toEqual(["status,made%2c at", "status1", "made, at2"]);

  const enter = () => fireEvent.keyDown(head("made, at"), { key: "Enter", shiftKey: true });
  enter();
  expect(asked()).toBe("status,-made%2c at");
  expect(screen.getByRole("columnheader", { name: /^made/ })).toHaveAttribute("aria-sort", "descending");
  enter();
  expect(asked()).toBe("status");

  // A server takes three. The next one takes the last one's place.
  for (const name of ["made, at", "total", "id"]) fireEvent.click(head(name), { shiftKey: true });
  expect(asked()).toBe("status,made%2c at,id");
  fireEvent.click(head("total"));
  expect(asked()).toBe("total");

  rerender(<Orders several={false} />);
  fireEvent.click(head("status"), { shiftKey: true });
  expect(asked()).toBe("status");
  expect(screen.getByRole("columnheader", { name: /^status/ })).not.toHaveAttribute("title");
});
