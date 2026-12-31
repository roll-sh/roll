import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import { AgentSetup } from "./agent-setup";
import { CiPrice } from "./ci-price";

afterEach(() => vi.useRealTimers());

test("the prompt for a coding agent is one click to copy", async () => {
  const writeText = vi.fn((_: string) => Promise.resolve());
  vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
  render(<AgentSetup className="" />);
  fireEvent.click(screen.getByRole("button", { name: /Set up with AI/ }));
  await waitFor(() => expect(screen.getByText("Prompt copied")).not.toHaveClass("invisible"));
  expect(writeText).toHaveBeenCalledWith("Read https://roll.sh/SKILL.md and set me up on roll.");
  vi.unstubAllGlobals();
});

test("a month of CI is priced here and elsewhere for the changes picked, and every price has its name", () => {
  render(<CiPrice />);
  const section = within(document.getElementById("ci")!);
  const github = () => section.getByRole("link", { name: "GitHub" }).closest("li");
  expect(section.getByRole("heading", { level: 2 })).toHaveTextContent("Checking 3,000 changes costs $57 on roll.");
  expect(github()).toHaveTextContent("GitHub: $1,721");
  // What isn't there yet says so, with what plain GitHub CI costs on roll beside it.
  expect(section.getByText("Coming soon")).toBeVisible();
  expect(section.getByText("with plain GitHub CI")).toHaveTextContent("$180 with plain GitHub CI");
  fireEvent.click(section.getByRole("button", { name: "10,000" }));
  expect(section.getByRole("heading", { level: 2 })).toHaveTextContent("Checking 10,000 changes costs $181 on roll.");
  expect(github()).toHaveTextContent("GitHub: $5,766");
  expect(section.getByRole("link", { name: "boat" }).closest("li")).toHaveTextContent("boat: $946");
  expect(section.getByRole("link", { name: "InstaBox" }).closest("li")).toHaveTextContent("InstaBox: $34,000, $33,500 of it for starts");
});

test("a change picked runs only the jobs it could break, until somebody runs them all", () => {
  vi.stubGlobal("IntersectionObserver", undefined);
  vi.useFakeTimers();
  render(<CiPrice />);
  const wait = (ticks: number) => { for (let i = 0; i < ticks; i++) act(() => void vi.advanceTimersByTime(1100)); };
  const used = () => screen.getByText(/minutes used$/, { selector: ".ck-count p" }).textContent;
  fireEvent.click(screen.getByRole("button", { name: "A button" }));
  // It waits for them from then on.
  wait(60);
  expect(used()).toBe("5 of 38 minutes used");
  expect(screen.getByRole("button", { name: /^Database/ })).toHaveTextContent("skipped");
  fireEvent.click(screen.getByRole("button", { name: "Run every job anyway" }));
  wait(60);
  expect(used()).toBe("38 of 38 minutes used");
  expect(screen.getByRole("status")).toHaveTextContent("A button: 38 of 38 minutes used.");
  vi.unstubAllGlobals();
});
