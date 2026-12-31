import { fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { everythingOnScreen } from "../on-screen";
import { Name } from "./name";
import { Traffic } from "./traffic";
import { Versions } from "./versions";
import { dollars, month, SLOTS } from "./visits";

beforeEach(everythingOnScreen);
afterEach(() => vi.unstubAllGlobals());

test("an older version of the website goes back online, and so does the newest", () => {
  render(<Versions />);
  const versions = screen.getByRole("group", { name: "Versions of the website" });
  const pick = (name: RegExp) => fireEvent.click(within(versions).getByRole("button", { name }));
  pick(/Berry week/);
  expect(screen.getByText("Berry week is online again.")).toBeVisible();
  pick(/SALE/);
  expect(screen.getByText("Rex’s sale is online.")).toBeVisible();
});

test("a drawn week costs the hours somebody was there, and nothing when nobody was", () => {
  expect(month(Array(SLOTS).fill(0))).toBe(0);
  expect(dollars(month(Array(SLOTS).fill(10)))).toBe("$21.02");
  expect(dollars(month(Array(SLOTS).fill(0), 1))).toBe("$21.02");

  render(<Traffic />);
  const price = () => Number(screen.getByText(/^\$\d+\.\d\d$/).textContent!.slice(1));
  const before = price();
  fireEvent.keyDown(screen.getByRole("slider"), { key: "ArrowUp" });
  expect(price()).toBeGreaterThan(before);
  expect(screen.getByRole("slider")).toHaveAttribute("aria-valuenow", "10");
});

test("a typed name becomes the address `roll up` would give it", () => {
  render(<Name />);
  const name = screen.getByRole("textbox");
  fireEvent.change(name, { target: { value: "Mom's Kitchen" } });
  expect(name).toHaveValue("mom-s-kitchen");
});
