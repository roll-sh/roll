import { render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { codeApi, type WorkItem } from "@/lib/code-api";
import { LinkedIssue } from "./linked-issue";

it("names a pull request's issue by its number and title, a link to it; its id until it's read", async () => {
  let done!: (w: WorkItem) => void;
  vi.spyOn(codeApi, "workById").mockReturnValue(new Promise((r) => (done = r)));
  render(<LinkedIssue id="wi_7" repo="acme/web" />);
  expect(screen.getByText("wi_7")).toBeInTheDocument();
  done({ id: "wi_7", number: 12, title: "Login fails", state: "open" } as WorkItem);
  const link = await screen.findByRole("link", { name: /#12\s*Login fails/ });
  expect(link).toHaveAttribute("href", "/acme/web/work/12");
});
