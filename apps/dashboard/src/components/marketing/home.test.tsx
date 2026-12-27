import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import { MarkStateProvider } from "@/components/mark-state";
import { PRODUCTS, productHref } from "@/lib/marketing";
import { AgentSetup } from "./agent-setup";
import { Bento } from "./bento";
import { CiPrice } from "./ci-price";
import { PreviewChat } from "./preview-chat";
import { SandboxPrice } from "./sandbox-price";

afterEach(() => vi.useRealTimers());

test("the homepage lists every product together, starting with app hosting", () => {
  render(<Bento />);
  const destinations = screen.getAllByRole("link").map((link) => link.getAttribute("href"));
  expect(destinations[0]).toBe(productHref("apps"));
  expect(destinations.sort()).toEqual(PRODUCTS.map((p) => productHref(p.slug)).sort());
});

test("the prompt for a coding agent is one click to copy", async () => {
  const writeText = vi.fn((_: string) => Promise.resolve());
  vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
  render(<AgentSetup className="" />);
  fireEvent.click(screen.getByRole("button", { name: /Set up with AI/ }));
  await waitFor(() => expect(screen.getByText("Prompt copied")).not.toHaveClass("invisible"));
  expect(writeText).toHaveBeenCalledWith("Read https://roll.sh/SKILL.md and set me up on roll.");
  vi.unstubAllGlobals();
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

test("a month of CI is priced for the changes picked", () => {
  render(<CiPrice />);
  const github = () => screen.getByText("GitHub").closest("div");
  expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Run CI on 100,000 changes for $2,052.");
  expect(github()).toHaveTextContent("$57,780");
  expect(screen.getByText(/start fees/)).toHaveTextContent("$417,604 with its start fees, and over its daily limit");
  fireEvent.click(screen.getByRole("button", { name: "10K a month" }));
  expect(screen.getByRole("heading", { level: 2 })).toHaveTextContent("Run CI on 10,000 changes for $205.");
  expect(github()).toHaveTextContent("$5,778");
  // 670,000 starts past the plan's at 5¢, and the machines' time.
  expect(screen.getByText(/start fees/)).toHaveTextContent(/^\$33,660 with its start fees$/);
});

test("sandbox estimates charge the selected running hours, and nothing asleep", () => {
  render(<SandboxPrice />);
  const estimate = screen.getByLabelText("Estimated monthly cost");
  const presets = within(screen.getByRole("group", { name: "Hours running per month" }));
  expect(estimate).toHaveTextContent("$1.15");
  fireEvent.click(presets.getByText("Asleep"));
  expect(estimate).toHaveTextContent("$0.00");
  fireEvent.click(presets.getByText("24/7"));
  expect(estimate).toHaveTextContent("$4.82");
  fireEvent.change(screen.getByRole("slider"), { target: { value: "100" } });
  expect(estimate).toHaveTextContent("$0.66");
});
