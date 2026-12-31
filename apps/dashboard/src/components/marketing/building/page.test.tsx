import { fireEvent, render, screen } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { MarkStateProvider } from "@/components/mark-state";
import { AgentsBuilding } from "./page";

test("answering everyone who knocks leaves the building quiet, and they can knock again", async () => {
  // jsdom lays nothing out, and the windows are placed by the page's width.
  vi.spyOn(document.documentElement, "clientWidth", "get").mockReturnValue(1280);
  render(<MarkStateProvider><AgentsBuilding /></MarkStateProvider>);
  await screen.findAllByRole("button", { name: /Asks:/ });
  for (const left of ["3 need you", "2 need you", "1 needs you"]) {
    fireEvent.click(screen.getByRole("button", { name: left }));
    const card = document.querySelector(".ab-card")!;
    fireEvent.click(card.querySelector("button")!);
  }
  expect(screen.queryAllByRole("button", { name: /Asks:/ })).toHaveLength(0);
  fireEvent.click(screen.getByRole("button", { name: "Let them knock again" }));
  expect(screen.getByRole("button", { name: "3 need you" })).toBeVisible();
});
