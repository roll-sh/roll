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

test("a month of CI is priced here and elsewhere for the changes picked, and every price has its name", () => {
  render(<CiPrice />);
  const section = within(document.getElementById("ci")!);
  const github = () => section.getByRole("link", { name: "GitHub" }).closest("li");
  expect(section.getByRole("heading", { level: 2 })).toHaveTextContent("Checking 1,000 changes costs $21 on roll.");
  expect(github()).toHaveTextContent("GitHub: $578");
  fireEvent.click(section.getByRole("button", { name: "10,000" }));
  expect(section.getByRole("heading", { level: 2 })).toHaveTextContent("Checking 10,000 changes costs $205 on roll.");
  expect(github()).toHaveTextContent("GitHub: $5,778");
});

test("a change picked runs only the checks it could break, until somebody runs them all", () => {
  vi.stubGlobal("IntersectionObserver", undefined);
  vi.useFakeTimers();
  render(<CiPrice />);
  const wait = (ticks: number) => { for (let i = 0; i < ticks; i++) act(() => void vi.advanceTimersByTime(1100)); };
  const ran = () => screen.getByText(/checks ran$/, { selector: ".ck-count p" }).textContent;
  fireEvent.click(screen.getByRole("button", { name: "The checkout" }));
  // It waits for them from then on.
  wait(60);
  expect(ran()).toBe("24 of 114 checks ran");
  expect(screen.getByRole("status")).toHaveTextContent("The checkout: 24 of 114 checks ran.");
  fireEvent.click(screen.getByRole("button", { name: "Run all 114 anyway" }));
  wait(130);
  expect(ran()).toBe("114 of 114 checks ran");
  vi.unstubAllGlobals();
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
