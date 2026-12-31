import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { MarkStateProvider } from "@/components/mark-state";
import { PRODUCTS, productHref } from "@/lib/marketing";
import { everythingOnScreen } from "../plain/on-screen";
import { End } from "./end";
import { Hero } from "./hero";
import { Night } from "./night";
import { Price } from "./price";
import { Shop } from "./shop/shop";

beforeEach(everythingOnScreen);
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});
/** Each step is set off by the one before. */
const wait = (steps: number) => { for (let i = 0; i < steps; i++) act(() => void vi.advanceTimersByTime(3500)); };

test("what somebody picks is built, opened to play with, and asleep once it's closed", () => {
  vi.useFakeTimers();
  render(<MarkStateProvider><Hero /></MarkStateProvider>);
  fireEvent.click(screen.getByRole("button", { name: /A waiting list/ }));
  expect(screen.getByText("Pip writes the page.")).toBeVisible();
  wait(4);
  // It waits for them from then on.
  wait(30);
  const site = within(screen.getByRole("group", { name: "web-bakery.up.roll.site" }));
  fireEvent.change(site.getByRole("textbox"), { target: { value: "Sam" } });
  fireEvent.click(site.getByRole("button", { name: "Save me a loaf" }));
  expect(site.getByRole("list")).toHaveTextContent("313Sam");
  fireEvent.click(site.getByRole("button", { name: "Close the website" }));
  expect(screen.getByRole("button", { name: /A waiting list/ })).toHaveTextContent("Free asleep");
  fireEvent.click(screen.getByRole("button", { name: "Visit it" }));
  expect(screen.getByRole("group", { name: "web-bakery.up.roll.site" })).toBeVisible();
});

test("people come and the shop grows, they go and it falls asleep, and every product is on it", () => {
  vi.useFakeTimers({ toFake: ["requestAnimationFrame", "cancelAnimationFrame", "performance"] });
  render(<Shop />);
  // A frame is never longer than a twentieth of a second.
  const seconds = (n: number) => act(() => void vi.advanceTimersByTime(n * 1000));
  const door = screen.getByRole("slider", { name: "People in the shop" });
  fireEvent.change(door, { target: { value: "300" } });
  seconds(6);
  expect(screen.getByText("6 copies of your app")).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Send them home" }));
  expect(door).toHaveValue("0");
  seconds(14);
  expect(screen.getByText("Asleep until the next visit")).toBeVisible();
  for (const p of PRODUCTS) {
    const link = screen.getByRole("link", { name: new RegExp(`^${p.name}`) });
    expect(link).toHaveAttribute("href", productHref(p.slug));
    expect(within(link).queryByText("not yet") !== null).toBe(!!p.status);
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
