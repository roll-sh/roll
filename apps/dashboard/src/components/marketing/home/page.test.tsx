import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { MarkStateProvider } from "@/components/mark-state";
import { PRODUCTS, productHref } from "@/lib/marketing";
import { everythingOnScreen } from "../plain/on-screen";
import { End } from "./end";
import { Grid } from "./grid";
import { Hero } from "./hero";
import { Night } from "./night";
import { Preview } from "./preview";
import { Price } from "./price";

beforeEach(everythingOnScreen);
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});
/** Each step is set off by the one before. */
const wait = (steps: number) => { for (let i = 0; i < steps; i++) act(() => void vi.advanceTimersByTime(3500)); };

test("what somebody picks is built, its website opens only when they ask, and it's asleep once that's closed", () => {
  vi.useFakeTimers();
  render(<MarkStateProvider><Hero /></MarkStateProvider>);
  fireEvent.click(screen.getByRole("button", { name: /A waiting list/ }));
  expect(screen.getByText("Pip writes the page.")).toBeVisible();
  wait(4);
  expect(screen.getByText("The waiting list is open.")).toBeVisible();
  expect(screen.queryByRole("group", { name: "web-bakery.up.roll.site" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Visit it" }));
  // It waits for them from then on.
  wait(30);
  const site = within(screen.getByRole("group", { name: "web-bakery.up.roll.site" }));
  fireEvent.change(site.getByRole("textbox"), { target: { value: "Sam" } });
  fireEvent.click(site.getByRole("button", { name: "Save me a loaf" }));
  expect(site.getByRole("list")).toHaveTextContent("313Sam");
  fireEvent.click(site.getByRole("button", { name: "Close the website" }));
  expect(screen.getByRole("button", { name: /A waiting list/ })).toHaveTextContent("Free asleep");
  // And on to the next one.
  wait(2);
  expect(screen.getByText("Nova writes the shop.")).toBeVisible();
});

test("every product has a card, and the ones customers can't have yet say so", async () => {
  render(<Grid />);
  // The cards' code has a file of its own.
  await screen.findByRole("link", { name: /^Postgres/ });
  for (const p of PRODUCTS) {
    const card = screen.getByRole("link", { name: new RegExp(`^${p.name}`) });
    expect(card).toHaveAttribute("href", productHref(p.slug));
    expect(within(card).queryByText("not yet") !== null).toBe(!!p.status);
  }
});

test("the night plays to the morning, and the fix goes live on a person's yes", () => {
  vi.useFakeTimers();
  render(<MarkStateProvider><Night /></MarkStateProvider>);
  expect(screen.getAllByText("Asleep, free")).toHaveLength(6);
  wait(30);
  expect(screen.getByText("08:10")).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Put it live" }));
  expect(screen.getByText("08:11")).toBeVisible();
});

test("the shop's month adds up, and the others are said in times, never in dollars", () => {
  render(<Price />);
  const total = screen.getByLabelText("Estimated monthly cost");
  expect(total).toHaveTextContent("$1.15");
  fireEvent.click(screen.getByRole("button", { name: "Asleep" }));
  expect(total).toHaveTextContent("$0.00");
  fireEvent.click(screen.getByRole("button", { name: "24/7" }));
  expect(total).toHaveTextContent("$4.82");
  expect(screen.getByText(/times as much/)).toHaveTextContent("E2B and Daytona charge 25 times as much for the same size. Modal charges 36 times as much.");
});

test("what somebody wants built is in the line their agent gets", async () => {
  const writeText = vi.fn((_: string) => Promise.resolve());
  vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
  render(<MarkStateProvider><End /></MarkStateProvider>);
  fireEvent.change(screen.getByRole("textbox"), { target: { value: "a site for my dog. " } });
  fireEvent.click(screen.getByRole("button", { name: "Copy for your agent" }));
  await waitFor(() => expect(screen.getByRole("button", { name: "Copied" })).toBeVisible());
  expect(writeText).toHaveBeenCalledWith("Read https://roll.sh/SKILL.md and set me up on roll. Then make me a site for my dog.");
});

test("asking the bot changes the preview once it has pushed, and it lands when you say so", () => {
  vi.useFakeTimers();
  render(<MarkStateProvider><Preview /></MarkStateProvider>);
  // The work goes on in steps, each set off by the one before.
  const wait = (steps: number) => { for (let i = 0; i < steps; i++) act(() => void vi.advanceTimersByTime(2000)); };
  const land = () => screen.getByRole("button", { name: "Approve and land" });
  expect(land()).toBeDisabled();
  fireEvent.click(screen.getByRole("button", { name: "Make green the default color." }));
  expect(screen.getByText("Reading product.ts")).toBeVisible();
  expect(screen.getByAltText(/as the pull request has it/)).toBeInTheDocument();
  wait(3);
  expect(screen.getByAltText(/changed: Make green the default color/)).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Make green the default color." })).toBeNull();

  // It waits for the visitor from then on, however long that takes.
  wait(30);
  expect(screen.getByText("web-pr1271-shop.preview.roll.site")).toBeVisible();
  fireEvent.click(land());
  expect(screen.getByText("web-shop.up.roll.site")).toBeVisible();
});
