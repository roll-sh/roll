import { fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { everythingOnScreen } from "../on-screen";
import { SearchPage } from "./page";
import { Podium } from "./podium";

beforeEach(everythingOnScreen);
afterEach(() => vi.unstubAllGlobals());
const press = (name: string) => fireEvent.click(screen.getByRole("button", { name }));
const look = (text: string) => fireEvent.change(screen.getByLabelText("Search the shop"), { target: { value: text } });

test("a misspelt search finds the thing, and a word it's taught is known in the box at the top", () => {
  render(<SearchPage />);
  look("lmap");
  expect(screen.getByText("“lmap” is lamp with two letters swapped.", { exact: false })).toBeVisible();
  look("brolly");
  expect(screen.getByText("Nothing by that name.")).toBeVisible();
  fireEvent.click(within(screen.getByRole("group", { name: "What brolly means" })).getByRole("button", { name: "Umbrella" }));
  expect(screen.getByText("One thing, umbrella first.")).toBeVisible();
});

test("the shop decides what comes first", () => {
  render(<Podium />);
  press("The cheapest");
  expect(screen.getByText("Coffee mug is first.")).toBeInTheDocument();
  press("Put teapot first");
  expect(screen.getByText("Teapot is first.")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "My own pick" })).toHaveAttribute("aria-pressed", "true");
});
