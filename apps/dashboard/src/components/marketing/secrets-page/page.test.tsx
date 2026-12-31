import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { MarkStateProvider } from "@/components/mark-state";
import { SecretsPage } from "./page";

beforeEach(() => {
  // Less motion, so every scene is at its end at once; and jsdom has no pointer capture.
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: query.includes("reduce"), media: query, addEventListener() {}, removeEventListener() {} }));
  Element.prototype.setPointerCapture = () => {};
});
afterEach(() => vi.unstubAllGlobals());

test("a name held opens only what it may see, and whoever looked is in the log", async () => {
  render(<MarkStateProvider><SecretsPage /></MarkStateProvider>);
  const open = () => document.querySelectorAll(".sc-row[data-open]").length;
  const hold = (who: string, look: () => void) => {
    const name = screen.getByRole("button", { name: who });
    fireEvent.pointerDown(name, { button: 0, pointerId: 1 });
    look();
    fireEvent.pointerUp(name, { pointerId: 1 });
    expect(open()).toBe(0);
  };
  hold("Jonas", () => expect(open()).toBe(0));
  hold("Mara", () => expect(open()).toBe(4));
  expect(await screen.findByRole("button", { name: "Cross out: Mara read 4 values in production" })).toBeVisible();

  fireEvent.click(screen.getByRole("button", { name: "development" }));
  hold("Jonas", () => expect(open()).toBe(4));
  hold("Ines", () => expect(open()).toBe(0));
  expect(screen.queryByRole("button", { name: /Cross out: Ines/ })).toBeNull();
});
