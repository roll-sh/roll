import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import { MarkStateProvider } from "@/components/mark-state";
import { PRODUCTS, productHref } from "@/lib/marketing";
import { Bento } from "./bento";
import { PreviewChat } from "./preview-chat";
import { SandboxPrice } from "./sandbox-price";

afterEach(() => vi.useRealTimers());

test("the homepage lists every product together, starting with app hosting", () => {
  render(<Bento />);
  const destinations = screen.getAllByRole("link").map((link) => link.getAttribute("href"));
  expect(destinations[0]).toBe(productHref("apps"));
  expect(destinations.sort()).toEqual(PRODUCTS.map((p) => productHref(p.slug)).sort());
});

test("asking the bot changes the preview once it has pushed, and it lands when you say so", () => {
  vi.useFakeTimers();
  render(<MarkStateProvider><PreviewChat /></MarkStateProvider>);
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
  expect(screen.getByText("shop.acme.com")).toBeVisible();
});

test("sandbox estimates include sleeping disk and track the selected running hours", () => {
  render(<SandboxPrice />);
  const estimate = screen.getByLabelText("Estimated monthly cost");
  const presets = within(screen.getByRole("group", { name: "Hours running per month" }));
  expect(estimate).toHaveTextContent("$1.59");
  fireEvent.click(presets.getByText("Asleep"));
  expect(estimate).toHaveTextContent("$0.58");
  fireEvent.click(presets.getByText("24/7"));
  expect(estimate).toHaveTextContent("$4.82");
  fireEvent.change(screen.getByRole("slider"), { target: { value: "100" } });
  expect(estimate).toHaveTextContent("$1.16");
});
