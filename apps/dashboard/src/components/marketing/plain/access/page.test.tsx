import { fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { everythingOnScreen } from "../on-screen";
import { Corridor } from "./corridor";
import { Drawers } from "./drawers";
import { Goodbye } from "./goodbye";
import { Peephole } from "./peephole";
import { toolsFor } from "./tools";

beforeEach(everythingOnScreen);
afterEach(() => vi.unstubAllGlobals());

test("how far an agent gets opens the doors, and a door that asks opens for a yes", () => {
  render(<Corridor />);
  const door = (name: string) => screen.getByRole("button", { name: new RegExp(`^${name}`) });
  fireEvent.click(screen.getByRole("radio", { name: "Read only" }));
  expect(door("Read the logs")).toHaveAccessibleName("Read the logs: open");
  expect(door("Add a domain")).toHaveAccessibleName("Add a domain: shut");
  fireEvent.click(screen.getByRole("radio", { name: "Ask first" }));
  expect(door("Add a domain")).toHaveAccessibleName("Add a domain: open");
  expect(door("Delete the database")).toHaveAccessibleName("Delete the database: asks you first");
  fireEvent.click(door("Delete the database"));
  expect(door("Delete the database")).toHaveAccessibleName("Delete the database: open, this once");
  expect(door("Open the secrets")).toHaveAccessibleName("Open the secrets: asks you first");
  fireEvent.click(screen.getByRole("radio", { name: "Full access" }));
  expect(door("Open the secrets")).toHaveAccessibleName("Open the secrets: open");
});

test("whoever knocks hears a yes for once, or a no with its reason", () => {
  render(<Peephole />);
  fireEvent.click(screen.getByRole("button", { name: "No" }));
  expect(screen.getByText(/hears your reason/)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Yes, this once" })).toBeNull();
});

test("a wish opens the drawers of the tools for it", () => {
  expect(toolsFor("Go back to the last version")[0]).toBe("apps_rollback_previous");
  expect(toolsFor("invite noor")).toEqual(["workspace_invite_member"]);
  expect(toolsFor("the")).toEqual([]);
  render(<Drawers />);
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "put it online" } });
  const open = within(screen.getByRole("list")).getAllByRole("listitem").filter((d) => d.dataset.open);
  expect(open.map((d) => d.textContent)).toContain("apps_deploy");
});

test("a removed agent can be connected again", () => {
  render(<Goodbye />);
  fireEvent.click(screen.getByRole("button", { name: "Remove Codex" }));
  fireEvent.click(screen.getByRole("button", { name: "Reconnect Codex" }));
  expect(screen.getByRole("button", { name: "Remove Codex" })).toBeVisible();
});
