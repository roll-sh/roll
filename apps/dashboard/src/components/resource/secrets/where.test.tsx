import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it } from "vitest";
import type { Environment } from "@/lib/secrets-api";
import { askWhere, WhereAsked } from "./where";

const envs = [
  { slug: "staging", name: "Staging", protected: false },
  { slug: "production", name: "Production", protected: true },
] as Environment[];

it("only the open environment is chosen, and a protected one goes with its name typed and never by a held key", async () => {
  render(<WhereAsked />);
  const answer = askWhere({ title: "Delete KEY?", envs, open: "staging", says: (on) => `Gone from ${on.map((e) => e.name).join(" and ")}.`, action: "Delete", danger: true, name: "KEY" });
  expect(await screen.findByText("Gone from Staging.")).toBeTruthy();
  await waitFor(() => expect(document.activeElement?.textContent).toBe("Cancel"));

  fireEvent.click(screen.getByRole("button", { name: "Production" }));
  expect(screen.getByText("Gone from Staging and Production.")).toBeTruthy();
  const yes = screen.getByRole<HTMLButtonElement>("button", { name: "Delete" });
  expect(yes.disabled).toBe(true);
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "Production" } });
  expect(yes.disabled).toBe(false);
  expect(fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter", repeat: true })).toBe(false);

  fireEvent.click(yes);
  expect(await answer).toEqual(["staging", "production"]);
});
